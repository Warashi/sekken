//! 採点専用の推論経路。重みを `Vec<f32>` に展開し、線形層は 1 回の読みの全行を
//! 1 つの行列積に通し、Mamba-3 の漸化式だけを行ごとに回す。
//!
//! candle の forward は、行列積のたびに gemm crate が行数に関わらず重みを
//! 詰め直すのと、演算ごとにテンソルを確保して dispatch するのとで、
//! 数文字の候補を数本読むだけでも forward 1 回に数 ms の固定費が付く。
//! ここでは重みをそのまま流し読みし、1 回の読みの費用を行列積の計算量だけにする。
//! 1 字ずつ行列積を回すと 15 MB の重みを毎字読んで帯域律速になるので、
//! 同じ回に読む連鎖の全位置をまとめて行列積に通し、重みは 1 回だけ読む。
//!
//! 各位置について in_proj の出力（係数の元）を残しておけば、漸化式だけを
//! 後から回し直して途中の節の状態を作れる。状態（層ごとに 2 × H × P × N）は
//! 連鎖の終わりだけ持ち、途中の節は係数から作る。

use std::sync::RwLock;

use anyhow::{Context as _, Result, bail};

use crate::config::{ModelConfig, Weight};
use crate::quant::{QInput, QMatrix, matmul_q};
use crate::simd;

/// 線形層の重み（出力 × 入力）。`Infer::int8` の後は int8 だけを持つ。
struct Linear {
    w: Vec<f32>,
    q: Option<QMatrix>,
}

impl Linear {
    fn new(w: Vec<f32>) -> Linear {
        Linear { w, q: None }
    }

    /// int8 にし、f32 の重みは捨てる。
    fn quantize(&mut self, inputs: usize) {
        let outputs = self.w.len() / inputs;
        self.q = Some(QMatrix::new(&self.w, outputs, inputs));
        self.w = Vec::new();
    }
}

struct Block {
    norm1: Vec<f32>,
    /// (proj_width, d_model)
    in_proj: Linear,
    mixer: Mixer,
    /// (d_model, inner)
    out_proj: Linear,
    norm2: Vec<f32>,
    /// (mlp_dim, d_model)
    gate: Linear,
    up: Linear,
    /// (d_model, mlp_dim)
    down: Linear,
}

/// Mamba-3 層の式。ファイルの重みの名前で決まる（`block0.mixer.a_log` があれば `Legacy`、
/// `block0.mixer.b_norm.weight` があれば `Official`）。
enum Mixer {
    /// 2026-09 までの自前の式（sekken-train の candle の学習）。新しい式のモデルに置き換えたら消す。
    Legacy(LegacyMixer),
    /// state-spaces/mamba の Mamba-3 SISO と同じ式（sekken-train の PyTorch の学習）。
    Official(OfficialMixer),
}

struct LegacyMixer {
    dt_bias: Vec<f32>,
    /// -exp(a_log)
    a: Vec<f32>,
    /// (heads, d_state / 2)
    theta_bias: Vec<f32>,
    lambda_bias: Vec<f32>,
    /// (heads, d_state)
    b_bias: Vec<f32>,
    c_bias: Vec<f32>,
    d_skip: Vec<f32>,
}

struct OfficialMixer {
    dt_bias: Vec<f32>,
    /// (d_state)。B, C の RMSNorm の重み。全 head で共有する。
    b_norm: Vec<f32>,
    c_norm: Vec<f32>,
    /// (heads, d_state)
    b_bias: Vec<f32>,
    c_bias: Vec<f32>,
    d_skip: Vec<f32>,
}

/// `Mixer` の種類。状態と in_proj の幅を決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MixerKind {
    Legacy,
    Official,
}

pub struct Infer {
    cfg: ModelConfig,
    kind: MixerKind,
    /// (vocab, d_model)
    embed: Vec<f32>,
    blocks: Vec<Block>,
    norm: Vec<f32>,
    /// 出力層。確定した文で逐次に動かす（`adapt`）ので、採点中に読み、
    /// 更新時に書き換えられるよう他の重みと分けて置く。
    head: RwLock<Head>,
    /// `adapt` で出力層を引き戻す先と強さ。設定しなければ引き戻さない。
    anchor: std::sync::OnceLock<Anchor>,
    /// 行列積を分けるスレッド数。
    threads: usize,
}

/// 確定した文で出力層を動かすたびに、元の重みへ引き戻す割合（学習率に掛ける）。
///
/// 引き戻さないと出力層は確定のたびに元の重みから離れ続け、本人の文 4,763 文で Wikipedia の先頭一致が
/// 37.7% から 19.1% に崩れた。10（学習率 3e-3 で 1 歩ごとに差の 3% を戻す）なら 37.5% で動かす前と
/// 区別がつかず、英数字を含む自分の文は 80.1% → 79.1%（有意でない）。3 は 35.8% で有意に下がった
/// （sekken-train の experiments/2026-10-13-adapt-anchor）。
pub const ADAPT_ANCHOR: f32 = 10.0;

/// `adapt` で引き戻す先の出力層。
struct Anchor {
    weight: Vec<f32>,
    bias: Vec<f32>,
    /// 1 歩ごとに元の重みとの差の `lr · strength` を戻す。
    strength: f32,
}

/// 出力層の重み。logits = hidden · weightᵀ + bias。
struct Head {
    /// (vocab, d_model)
    weight: Vec<f32>,
    /// (vocab)。学習側は bias を持たないので、ファイルに無ければ零。
    bias: Vec<f32>,
    /// `Infer::int8` の後の int8 の重み。`adapt` は f32 の重みを動かしてから作り直す。
    q: Option<QMatrix>,
}

/// `adapt` で動かす出力層の部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plastic {
    /// 重みと bias の両方。
    Head,
    /// bias だけ。
    Bias,
}

/// 1 本の連鎖。`state` の続きとして `ids` を順に読む。
pub struct Chain<'a> {
    pub state: &'a [f32],
    pub ids: &'a [u32],
}

/// 連鎖をまとめて読んだ結果。位置は連鎖の順に並ぶ。
pub struct Read {
    /// 位置ごとの各層の in_proj 出力（n_layers × proj_width）。状態の作り直しに使う。
    pub proj: Vec<f32>,
    /// 位置ごとの最終層の正規化済み出力（d_model）。logits はこれと head の内積。
    pub hidden: Vec<f32>,
    /// 位置ごとの logits の log-sum-exp。
    pub lse: Vec<f32>,
    /// 連鎖ごとの読み終えた状態。
    pub states: Vec<Vec<f32>>,
}

impl Infer {
    pub fn new(cfg: ModelConfig, weights: &[Weight]) -> Result<Infer> {
        let get = |name: &str| -> Result<Vec<f32>> {
            weights
                .iter()
                .find(|(n, _, _)| n == name)
                .map(|(_, _, v)| v.clone())
                .with_context(|| format!("weight {name} not found"))
        };
        let kind = if weights
            .iter()
            .any(|(n, _, _)| n == "block0.mixer.b_norm.weight")
        {
            MixerKind::Official
        } else {
            MixerKind::Legacy
        };
        let mut blocks = Vec::with_capacity(cfg.n_layers);
        for i in 0..cfg.n_layers {
            let p = |s: &str| format!("block{i}.{s}");
            let mixer = match kind {
                MixerKind::Legacy => Mixer::Legacy(LegacyMixer {
                    dt_bias: get(&p("mixer.dt_bias"))?,
                    a: get(&p("mixer.a_log"))?.iter().map(|a| -a.exp()).collect(),
                    theta_bias: get(&p("mixer.theta_bias"))?,
                    lambda_bias: get(&p("mixer.lambda_bias"))?,
                    b_bias: get(&p("mixer.b_bias"))?,
                    c_bias: get(&p("mixer.c_bias"))?,
                    d_skip: get(&p("mixer.d_skip"))?,
                }),
                MixerKind::Official => Mixer::Official(OfficialMixer {
                    dt_bias: get(&p("mixer.dt_bias"))?,
                    b_norm: get(&p("mixer.b_norm.weight"))?,
                    c_norm: get(&p("mixer.c_norm.weight"))?,
                    b_bias: get(&p("mixer.b_bias"))?,
                    c_bias: get(&p("mixer.c_bias"))?,
                    d_skip: get(&p("mixer.d_skip"))?,
                }),
            };
            blocks.push(Block {
                norm1: get(&p("norm1.weight"))?,
                in_proj: Linear::new(get(&p("mixer.in_proj.weight"))?),
                mixer,
                out_proj: Linear::new(get(&p("mixer.out_proj.weight"))?),
                norm2: get(&p("norm2.weight"))?,
                gate: Linear::new(get(&p("mlp.gate.weight"))?),
                up: Linear::new(get(&p("mlp.up.weight"))?),
                down: Linear::new(get(&p("mlp.down.weight"))?),
            });
        }
        let head = Head {
            weight: get("head.weight")?,
            bias: get("head.bias").unwrap_or_else(|_| vec![0.0; cfg.vocab_size]),
            q: None,
        };
        if head.weight.len() != cfg.vocab_size * cfg.d_model || head.bias.len() != cfg.vocab_size {
            bail!("head shape does not match config");
        }
        let infer = Infer {
            embed: get("embed.weight")?,
            norm: get("norm.weight")?,
            head: RwLock::new(head),
            anchor: std::sync::OnceLock::new(),
            blocks,
            threads: 1,
            cfg,
            kind,
        };
        if infer.blocks[0].in_proj.w.len() != infer.proj_width() * infer.cfg.d_model {
            bail!("in_proj shape does not match config");
        }
        if !infer.cfg.d_state.is_multiple_of(2) || infer.cfg.d_state > MAX_STATE {
            bail!("d_state must be even and at most {MAX_STATE}");
        }
        Ok(infer)
    }

    /// 行列積を rayon で `threads` 本に分ける。0 なら 1 本。
    pub fn with_threads(mut self, threads: usize) -> Infer {
        self.threads = threads.max(1);
        self
    }

    /// 線形層（in_proj、out_proj、MLP、出力層）を int8 の行列積にする。重みは出力の行ごと、
    /// 入力は行ごとに量子化する（`quant`）。埋め込み・正規化・漸化式は f32 のまま。
    /// 出力層は `adapt` で動かすので f32 の重みも残す。
    pub fn int8(mut self) -> Infer {
        let (d, inner, m) = (self.cfg.d_model, self.inner(), self.cfg.mlp_dim);
        for blk in &mut self.blocks {
            blk.in_proj.quantize(d);
            blk.out_proj.quantize(inner);
            blk.gate.quantize(d);
            blk.up.quantize(d);
            blk.down.quantize(m);
        }
        let head = self.head.get_mut().unwrap();
        head.q = Some(QMatrix::new(&head.weight, self.cfg.vocab_size, d));
        self
    }

    pub fn config(&self) -> &ModelConfig {
        &self.cfg
    }

    fn inner(&self) -> usize {
        self.cfg.n_heads * self.cfg.head_dim
    }

    /// in_proj の出力の幅。`Legacy` は [z, x, B, C, dt, θ (H × N/2), λ]、
    /// `Official` は [z, x, B, C, dt, A, trap, 角 (R)]。
    pub fn proj_width(&self) -> usize {
        let h = self.cfg.n_heads;
        let n = self.cfg.d_state;
        match self.kind {
            MixerKind::Legacy => 2 * self.inner() + 2 * n + h + h * n / 2 + h,
            MixerKind::Official => 2 * self.inner() + 2 * n + 3 * h + rope_angles(n),
        }
    }

    /// 1 層分の状態の長さ。
    fn layer_state_len(&self) -> usize {
        self.cfg.n_heads * self.head_state_len()
    }

    /// 1 head 分の状態の長さ。層の状態は head ごとにこの長さで並ぶ。
    /// `Legacy` は h と v_prev（P × N ずつ）と累積角（N / 2）、
    /// `Official` は h（P × N）、回した k_prev（N）、x_prev（P）、累積角（R）。
    fn head_state_len(&self) -> usize {
        let (p, n) = (self.cfg.head_dim, self.cfg.d_state);
        match self.kind {
            MixerKind::Legacy => 2 * p * n + n / 2,
            MixerKind::Official => p * n + n + p + rope_angles(n),
        }
    }

    pub fn state_len(&self) -> usize {
        self.cfg.n_layers * self.layer_state_len()
    }

    pub fn init_state(&self) -> Vec<f32> {
        vec![0.0; self.state_len()]
    }

    /// `dst` (rows × out) = `x` (rows × in) · `w` (out × in)^T
    fn linear(&self, x: &[f32], rows: usize, w: &Linear, dst: &mut [f32]) {
        self.matmul(x, rows, &w.w, w.q.as_ref(), dst);
    }

    /// `q` があれば int8、無ければ f32 の `w` で行列積を取る。
    fn matmul(&self, x: &[f32], rows: usize, w: &[f32], q: Option<&QMatrix>, dst: &mut [f32]) {
        if rows == 0 {
            return;
        }
        if let Some(q) = q {
            debug_assert_eq!(dst.len(), rows * q.rows());
            matmul_q(x, rows, q, dst, self.threads);
            return;
        }
        let k = x.len() / rows;
        let n = w.len() / k;
        debug_assert_eq!(dst.len(), rows * n);
        matmul_t(x, rows, k, w, n, dst, self.threads);
    }

    /// 連鎖をまとめて読む。連鎖同士は独立でなければならない。
    pub fn read(&self, chains: &[Chain]) -> Read {
        let d = self.cfg.d_model;
        let inner = self.inner();
        let w = self.proj_width();
        let m = self.cfg.mlp_dim;
        let v = self.cfg.vocab_size;
        let rows: usize = chains.iter().map(|c| c.ids.len()).sum();
        let mut states: Vec<Vec<f32>> = chains.iter().map(|c| c.state.to_vec()).collect();

        let mut x = vec![0.0f32; rows * d];
        let mut r = 0;
        for c in chains {
            for &id in c.ids {
                let id = id as usize;
                x[r * d..(r + 1) * d].copy_from_slice(&self.embed[id * d..(id + 1) * d]);
                r += 1;
            }
        }
        let mut proj_all = vec![0.0f32; rows * self.cfg.n_layers * w];
        let mut xn = vec![0.0f32; rows * d];
        let mut proj = vec![0.0f32; rows * w];
        let mut y = vec![0.0f32; rows * inner];
        let mut out = vec![0.0f32; rows * d];
        let mut g = vec![0.0f32; rows * m];
        let mut u = vec![0.0f32; rows * m];
        let lsl = self.layer_state_len();
        let hl = self.head_state_len();
        let (h, p) = (self.cfg.n_heads, self.cfg.head_dim);
        // head ごとの mixer の出力 (heads × rows × head_dim)。head を並列に回すために
        // 行ではなく head を外側にし、後で (rows × inner) に並べ直す。
        let mut y_heads = vec![0.0f32; h * rows * p];
        for (l, blk) in self.blocks.iter().enumerate() {
            rms_norm_rows(&x, &blk.norm1, &mut xn, d);
            self.linear(&xn, rows, &blk.in_proj, &mut proj);
            proj_all
                .chunks_exact_mut(self.cfg.n_layers * w)
                .zip(proj.chunks_exact(w))
                .for_each(|(all, row)| all[l * w..(l + 1) * w].copy_from_slice(row));
            // 各連鎖のこの層の状態を head ごとに分けて、head を並列に進める。
            let mut per_head: Vec<Vec<&mut [f32]>> =
                (0..h).map(|_| Vec::with_capacity(chains.len())).collect();
            for state in states.iter_mut() {
                for (hd, sl) in state[l * lsl..(l + 1) * lsl]
                    .chunks_exact_mut(hl)
                    .enumerate()
                {
                    per_head[hd].push(sl);
                }
            }
            let lens: Vec<usize> = chains.iter().map(|c| c.ids.len()).collect();
            let run = |hd: usize, sts: Vec<&mut [f32]>, yh: &mut [f32]| {
                let mut r = 0;
                for (st, &len) in sts.into_iter().zip(&lens) {
                    for _ in 0..len {
                        self.scan_head(
                            blk,
                            hd,
                            st,
                            &proj[r * w..(r + 1) * w],
                            Some(&mut yh[r * p..(r + 1) * p]),
                        );
                        r += 1;
                    }
                }
            };
            if self.threads > 1 {
                use rayon::prelude::*;
                per_head
                    .into_par_iter()
                    .zip(y_heads.par_chunks_exact_mut(rows * p))
                    .enumerate()
                    .for_each(|(hd, (sts, yh))| run(hd, sts, yh));
            } else {
                for (hd, (sts, yh)) in per_head
                    .into_iter()
                    .zip(y_heads.chunks_exact_mut(rows * p))
                    .enumerate()
                {
                    run(hd, sts, yh);
                }
            }
            for r in 0..rows {
                let z = &proj[r * w..r * w + inner];
                for hd in 0..h {
                    let src = &y_heads[(hd * rows + r) * p..(hd * rows + r + 1) * p];
                    let dst = &mut y[r * inner + hd * p..r * inner + (hd + 1) * p];
                    simd::mul_silu(dst, src, &z[hd * p..(hd + 1) * p]);
                }
            }
            self.linear(&y, rows, &blk.out_proj, &mut out);
            for (a, b) in x.iter_mut().zip(&out) {
                *a += b;
            }
            rms_norm_rows(&x, &blk.norm2, &mut xn, d);
            self.linear(&xn, rows, &blk.gate, &mut g);
            self.linear(&xn, rows, &blk.up, &mut u);
            simd::silu_mul(&mut g, &u);
            self.linear(&g, rows, &blk.down, &mut out);
            for (a, b) in x.iter_mut().zip(&out) {
                *a += b;
            }
        }
        rms_norm_rows(&x, &self.norm, &mut xn, d);
        let mut logits = vec![0.0f32; rows * v];
        self.logits(&xn, rows, &mut logits);
        let lse: Vec<f32> = if self.threads > 1 {
            use rayon::prelude::*;
            logits.par_chunks_exact(v).map(simd::log_sum_exp).collect()
        } else {
            logits.chunks_exact(v).map(simd::log_sum_exp).collect()
        };
        Read {
            proj: proj_all,
            hidden: xn,
            lse,
            states,
        }
    }

    /// 読み終えた位置の係数 `proj`（位置 × n_layers × proj_width）を使って、
    /// `state` を出力を作らずに進める。
    pub fn rescan(&self, state: &mut [f32], proj: &[f32]) {
        let w = self.proj_width();
        let lsl = self.layer_state_len();
        let hl = self.head_state_len();
        for pos in proj.chunks_exact(self.cfg.n_layers * w) {
            for (l, blk) in self.blocks.iter().enumerate() {
                for (hd, st) in state[l * lsl..(l + 1) * lsl]
                    .chunks_exact_mut(hl)
                    .enumerate()
                {
                    self.scan_head(blk, hd, st, &pos[l * w..(l + 1) * w], None);
                }
            }
        }
    }

    /// `hidden`（rows × d_model）の各行の logits（rows × vocab）。
    fn logits(&self, hidden: &[f32], rows: usize, dst: &mut [f32]) {
        let head = self.head.read().unwrap();
        self.matmul(hidden, rows, &head.weight, head.q.as_ref(), dst);
        for row in dst.chunks_exact_mut(self.cfg.vocab_size) {
            for (l, b) in row.iter_mut().zip(&head.bias) {
                *l += b;
            }
        }
    }

    /// `hidden` に対する語 `id` の対数確率。`lse` はその位置の log-sum-exp。
    pub fn log_prob(&self, hidden: &[f32], lse: f32, id: u32) -> f32 {
        self.log_prob_input(&HeadInput(None), hidden, lse, id)
    }

    /// 同じ位置の語を何度も問うときのために、`hidden` を出力層の入力として量子化しておく。
    /// 出力層が f32 なら何もしない。
    pub fn head_input(&self, hidden: &[f32]) -> HeadInput {
        let head = self.head.read().unwrap();
        HeadInput(head.q.as_ref().map(|q| q.quantize_input(hidden)))
    }

    /// `log_prob` を、`head_input` で量子化しておいた `hidden` で取る。値は `log_prob` と同じ。
    pub fn log_prob_input(&self, input: &HeadInput, hidden: &[f32], lse: f32, id: u32) -> f32 {
        let d = self.cfg.d_model;
        let id = id as usize;
        let head = self.head.read().unwrap();
        // log-sum-exp と同じ行列積の値にしないと、確率の和が 1 からずれる。
        let logit = match (&head.q, &input.0) {
            (Some(q), Some(x)) => q.dot_row_input(id, x),
            (Some(q), None) => q.dot_row(id, hidden),
            (None, _) => dot(&head.weight[id * d..(id + 1) * d], hidden),
        };
        logit + head.bias[id] - lse
    }

    /// 出力層を delta 則で 1 歩動かす。`hidden` の各行（rows × d_model）で
    /// `targets` の語が正解のとき、交差エントロピーの勾配 (p − onehot) hᵀ を
    /// 全行で足し合わせ、`lr` 倍を引く。他の層は動かさない。
    /// 更新前の各行の正解の負の対数尤度の和を返す。
    pub fn adapt(&self, hidden: &[f32], targets: &[u32], lr: f32, plastic: Plastic) -> f64 {
        let v = self.cfg.vocab_size;
        let d = self.cfg.d_model;
        let rows = targets.len();
        assert_eq!(hidden.len(), rows * d);
        if rows == 0 {
            return 0.0;
        }
        let mut grad = vec![0.0f32; rows * v];
        self.logits(hidden, rows, &mut grad);
        let mut nll = 0.0;
        for (row, &t) in grad.chunks_exact_mut(v).zip(targets) {
            let lse = simd::log_sum_exp(row);
            nll -= f64::from(row[t as usize] - lse);
            for l in row.iter_mut() {
                *l = (*l - lse).exp();
            }
            row[t as usize] -= 1.0;
        }
        let mut head = self.head.write().unwrap();
        if let Some(anchor) = self.anchor.get() {
            // 元の重みとの差を一定の割合で戻してから動かす（減衰を勾配と分けた形）。
            let k = (lr * anchor.strength).min(1.0);
            for (b, b0) in head.bias.iter_mut().zip(&anchor.bias) {
                *b -= k * (*b - b0);
            }
            if plastic == Plastic::Head {
                for (w, w0) in head.weight.iter_mut().zip(&anchor.weight) {
                    *w -= k * (*w - w0);
                }
            }
        }
        for (b, col) in head.bias.iter_mut().enumerate() {
            let g: f32 = (0..rows).map(|r| grad[r * v + b]).sum();
            *col -= lr * g;
        }
        if plastic == Plastic::Head {
            // ΔW (vocab × d) = gradᵀ (vocab × rows) · hidden (rows × d)。matmul_t は
            // x (m × k) · w (n × k)ᵀ なので、grad と hidden を転置して渡す。
            let mut grad_t = vec![0.0f32; v * rows];
            for r in 0..rows {
                for b in 0..v {
                    grad_t[b * rows + r] = grad[r * v + b];
                }
            }
            let mut hidden_t = vec![0.0f32; d * rows];
            for r in 0..rows {
                for i in 0..d {
                    hidden_t[i * rows + r] = hidden[r * d + i];
                }
            }
            let mut delta = vec![0.0f32; v * d];
            matmul_t(&grad_t, v, rows, &hidden_t, d, &mut delta, self.threads);
            for (w, g) in head.weight.iter_mut().zip(&delta) {
                *w -= lr * g;
            }
            if head.q.is_some() {
                head.q = Some(QMatrix::new(&head.weight, v, d));
            }
        }
        nll
    }

    /// `adapt` で出力層を `head`（`head.weight` と `head.bias`。bias が無ければ零）へ引き戻すようにする。
    /// 動かした出力層を読み込んで始めるときも、元のモデルの出力層を渡す。`strength` が 0 以下なら
    /// 引き戻さない。2 度目以降の呼び出しは無視する。
    pub fn set_anchor(&self, head: &[Weight], strength: f32) {
        if strength <= 0.0 {
            return;
        }
        let find = |name: &str| head.iter().find(|(n, _, _)| n == name).map(|w| w.2.clone());
        let Some(weight) = find("head.weight") else {
            return;
        };
        if weight.len() != self.cfg.vocab_size * self.cfg.d_model {
            return;
        }
        let bias = find("head.bias").unwrap_or_else(|| vec![0.0; self.cfg.vocab_size]);
        let _ = self.anchor.set(Anchor {
            weight,
            bias,
            strength,
        });
    }

    /// 出力層の今の重み。ファイルの重みの `head.weight` と `head.bias` を置き換えて
    /// `adapt` の結果を保存するのに使う。
    pub fn head_weights(&self) -> Vec<Weight> {
        let head = self.head.read().unwrap();
        vec![
            (
                "head.weight".into(),
                vec![self.cfg.vocab_size, self.cfg.d_model],
                head.weight.clone(),
            ),
            (
                "head.bias".into(),
                vec![self.cfg.vocab_size],
                head.bias.clone(),
            ),
        ]
    }

    /// 1 つの head の漸化式を 1 位置進める。`state` はその head の分
    /// （h、v_prev、累積角の順）。`y` を渡すと mixer の出力のうち head の分
    /// （head_dim、z を掛ける前）を書く。
    fn scan_head(
        &self,
        blk: &Block,
        hd: usize,
        state: &mut [f32],
        proj: &[f32],
        y: Option<&mut [f32]>,
    ) {
        match &blk.mixer {
            Mixer::Legacy(m) => self.scan_head_legacy(m, hd, state, proj, y),
            Mixer::Official(m) => self.scan_head_official(m, hd, state, proj, y),
        }
    }

    fn scan_head_legacy(
        &self,
        blk: &LegacyMixer,
        hd: usize,
        state: &mut [f32],
        proj: &[f32],
        y: Option<&mut [f32]>,
    ) {
        let h = self.cfg.n_heads;
        let p = self.cfg.head_dim;
        let n = self.cfg.d_state;
        let inner = h * p;
        let (_z, rest) = proj.split_at(inner);
        let (x, rest) = rest.split_at(inner);
        let (b, rest) = rest.split_at(n);
        let (c, rest) = rest.split_at(n);
        let (dt, rest) = rest.split_at(h);
        let (theta, lam) = rest.split_at(h * n / 2);
        let (hs, rest) = state.split_at_mut(p * n);
        let (vp, phi) = rest.split_at_mut(p * n);

        let mut b_rot = [0.0f32; MAX_STATE];
        let mut c_rot = [0.0f32; MAX_STATE];
        let delta = softplus(dt[hd] + blk.dt_bias[hd]);
        let alpha = (delta * blk.a[hd]).exp();
        let lambda = sigmoid(lam[hd] + blk.lambda_bias[hd]);
        let gamma = lambda * delta;
        let beta = (1.0 - lambda) * delta * alpha;
        let mut dtheta = [0.0f32; MAX_STATE / 2];
        for (d, (t, tb)) in dtheta.iter_mut().zip(
            theta[hd * n / 2..(hd + 1) * n / 2]
                .iter()
                .zip(&blk.theta_bias[hd * n / 2..]),
        ) {
            *d = (t + tb) * delta;
        }
        let mut sin = [0.0f32; MAX_STATE / 2];
        let mut cos = [0.0f32; MAX_STATE / 2];
        simd::advance_angles(phi, &dtheta[..n / 2], &mut sin[..n / 2], &mut cos[..n / 2]);
        let bias = hd * n..(hd + 1) * n;
        simd::rotate_pairs(
            b,
            rms_scale(b),
            &blk.b_bias[bias.clone()],
            &sin[..n / 2],
            &cos[..n / 2],
            &mut b_rot[..n],
        );
        simd::rotate_pairs(
            c,
            rms_scale(c),
            &blk.c_bias[bias],
            &sin[..n / 2],
            &cos[..n / 2],
            &mut c_rot[..n],
        );
        let xh = &x[hd * p..(hd + 1) * p];
        let mut y = y;
        for pi in 0..p {
            let xv = xh[pi];
            let hrow = &mut hs[pi * n..(pi + 1) * n];
            let vrow = &mut vp[pi * n..(pi + 1) * n];
            let acc = step_row(hrow, vrow, &b_rot[..n], &c_rot[..n], xv, alpha, beta, gamma);
            if let Some(y) = y.as_deref_mut() {
                y[pi] = acc + xv * blk.d_skip[hd];
            }
        }
    }

    /// `Official` の 1 head を 1 位置進める。式は sekken-train の `python/sekken_lm/model.py`
    /// （公式の `mamba3_siso_step_ref`）と同じ。`state` は h、k_prev、x_prev、累積角の順。
    fn scan_head_official(
        &self,
        m: &OfficialMixer,
        hd: usize,
        state: &mut [f32],
        proj: &[f32],
        y: Option<&mut [f32]>,
    ) {
        let h = self.cfg.n_heads;
        let p = self.cfg.head_dim;
        let n = self.cfg.d_state;
        let r = rope_angles(n);
        let inner = h * p;
        let (_z, rest) = proj.split_at(inner);
        let (x, rest) = rest.split_at(inner);
        let (b, rest) = rest.split_at(n);
        let (c, rest) = rest.split_at(n);
        let (dd_dt, rest) = rest.split_at(h);
        let (dd_a, rest) = rest.split_at(h);
        let (trap, angles) = rest.split_at(h);
        let (hs, rest) = state.split_at_mut(p * n);
        let (k_prev, rest) = rest.split_at_mut(n);
        let (x_prev, phi) = rest.split_at_mut(p);

        let dt = softplus(dd_dt[hd] + m.dt_bias[hd]);
        let a = (-heavy_tail(dd_a[hd])).min(-A_FLOOR);
        let alpha = (a * dt).exp();
        let lambda = sigmoid(trap[hd]);
        let gamma = lambda * dt;
        let beta = (1.0 - lambda) * dt * alpha;
        let mut sin = [0.0f32; MAX_STATE / 2];
        let mut cos = [0.0f32; MAX_STATE / 2];
        let (sin, cos) = (&mut sin[..r], &mut cos[..r]);
        simd::official_angles(phi, &angles[..r], dt, sin, cos);
        let mut k = [0.0f32; MAX_STATE];
        let mut q = [0.0f32; MAX_STATE];
        let bias = hd * n..(hd + 1) * n;
        norm_bias_rotate(b, &m.b_norm, &m.b_bias[bias.clone()], sin, cos, &mut k[..n]);
        norm_bias_rotate(c, &m.c_norm, &m.c_bias[bias], sin, cos, &mut q[..n]);
        let xh = &x[hd * p..(hd + 1) * p];
        let coef = OfficialStep {
            k_prev,
            k: &k[..n],
            q: &q[..n],
            x_prev,
            x: xh,
            alpha,
            beta,
            gamma,
        };
        let mut acc = [0.0f32; MAX_HEAD_DIM];
        official_rows(hs, &coef, &mut acc[..p]);
        if let Some(y) = y {
            for ((y, a), xv) in y.iter_mut().zip(&acc[..p]).zip(xh) {
                *y = a + xv * m.d_skip[hd];
            }
        }
        k_prev.copy_from_slice(&k[..n]);
        x_prev.copy_from_slice(xh);
    }
}

/// 出力層の入力として量子化した位置の出力（`Infer::head_input`）。
pub struct HeadInput(Option<QInput>);

/// d_state の上限。回した B、C をスタックに置くため。
const MAX_STATE: usize = 256;

/// head_dim の上限。`Official` の 1 head の内積をスタックに置くため。
const MAX_HEAD_DIM: usize = 256;

/// `Official` の 1 head を 1 位置進める係数。状態の行 pi は
/// `alpha h + beta x_prev[pi] k_prev + gamma x[pi] k` に進む。
struct OfficialStep<'a> {
    k_prev: &'a [f32],
    k: &'a [f32],
    q: &'a [f32],
    x_prev: &'a [f32],
    x: &'a [f32],
    alpha: f32,
    beta: f32,
    gamma: f32,
}

/// `Official` の状態 `hs`（head_dim × d_state）の各行を進め、q との内積を `acc` に書く。
/// 内積は d_state 方向に SIMD で溜めるので、和の順は 1 要素ずつの式と違い最下位の桁が
/// 変わりうる。
fn official_rows(hs: &mut [f32], s: &OfficialStep, acc: &mut [f32]) {
    let n = s.k.len();
    #[cfg(target_arch = "x86_64")]
    if n.is_multiple_of(8) && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        // avx2 と fma は上で確かめた。
        return unsafe { official_rows_avx2(hs, s, acc) };
    }
    #[cfg(target_arch = "aarch64")]
    if n.is_multiple_of(4) {
        return official_rows_neon(hs, s, acc);
    }
    for (pi, (hrow, a)) in hs.chunks_exact_mut(n).zip(acc.iter_mut()).enumerate() {
        let (bx, gx) = (s.beta * s.x_prev[pi], s.gamma * s.x[pi]);
        let mut total = 0.0f32;
        for i in 0..n {
            let v = s.alpha * hrow[i] + bx * s.k_prev[i] + gx * s.k[i];
            hrow[i] = v;
            total += v * s.q[i];
        }
        *a = total;
    }
}

/// `official_rows` の AVX2 版。1 行を 8 個ずつ FMA で溜め、4 行分の和を hadd でまとめて畳む。
/// d_state は 8 の倍数。
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
fn official_rows_avx2(hs: &mut [f32], s: &OfficialStep, acc: &mut [f32]) {
    use std::arch::x86_64::*;
    let n = s.k.len();
    let rows = acc.len().min(hs.len() / n);
    let av = _mm256_set1_ps(s.alpha);
    // 添字は n（8 の倍数）と rows に収めている。
    let load = |v: &[f32], i: usize| unsafe { _mm256_loadu_ps(v.as_ptr().add(i)) };
    let row = |hs: &mut [f32], pi: usize| -> __m256 {
        let bx = _mm256_set1_ps(s.beta * s.x_prev[pi]);
        let gx = _mm256_set1_ps(s.gamma * s.x[pi]);
        let hrow = &mut hs[pi * n..(pi + 1) * n];
        let mut total = _mm256_setzero_ps();
        for i in (0..n).step_by(8) {
            let v = _mm256_fmadd_ps(
                gx,
                load(s.k, i),
                _mm256_fmadd_ps(bx, load(s.k_prev, i), _mm256_mul_ps(av, load(hrow, i))),
            );
            unsafe { _mm256_storeu_ps(hrow.as_mut_ptr().add(i), v) };
            total = _mm256_fmadd_ps(v, load(s.q, i), total);
        }
        total
    };
    let full = rows / 4 * 4;
    for p0 in (0..full).step_by(4) {
        let t: [__m256; 4] = std::array::from_fn(|j| row(hs, p0 + j));
        // 下位 128 bit と上位 128 bit に 4 行の部分和が並ぶので、足して 4 個にする。
        let h = _mm256_hadd_ps(_mm256_hadd_ps(t[0], t[1]), _mm256_hadd_ps(t[2], t[3]));
        let sum = _mm_add_ps(_mm256_castps256_ps128(h), _mm256_extractf128_ps::<1>(h));
        unsafe { _mm_storeu_ps(acc.as_mut_ptr().add(p0), sum) };
    }
    for (pi, a) in acc.iter_mut().enumerate().take(rows).skip(full) {
        let t = row(hs, pi);
        let mut lanes = [0.0f32; 8];
        unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), t) };
        *a = lanes.iter().sum();
    }
}

/// `official_rows` の NEON 版。1 行を 4 個ずつ FMA で溜める。d_state は 4 の倍数。
#[cfg(target_arch = "aarch64")]
fn official_rows_neon(hs: &mut [f32], s: &OfficialStep, acc: &mut [f32]) {
    use std::arch::aarch64::*;
    let n = s.k.len();
    // NEON は aarch64 の基本命令。添字は n（4 の倍数）に収めている。
    unsafe {
        let av = vdupq_n_f32(s.alpha);
        let load = |v: &[f32], i: usize| vld1q_f32(v.as_ptr().add(i));
        for (pi, (hrow, a)) in hs.chunks_exact_mut(n).zip(acc.iter_mut()).enumerate() {
            let bx = vdupq_n_f32(s.beta * s.x_prev[pi]);
            let gx = vdupq_n_f32(s.gamma * s.x[pi]);
            let mut total = vdupq_n_f32(0.0);
            for i in (0..n).step_by(4) {
                let v = vfmaq_f32(
                    vfmaq_f32(vmulq_f32(av, load(hrow, i)), bx, load(s.k_prev, i)),
                    gx,
                    load(s.k, i),
                );
                vst1q_f32(hrow.as_mut_ptr().add(i), v);
                total = vfmaq_f32(total, v, load(s.q, i));
            }
            *a = vaddvq_f32(total);
        }
    }
}

/// 状態の 1 行（d_state 個）を 1 位置進め、C との内積を返す。
/// 4 個ずつの組で書いて自動ベクトル化に乗せる。d_state は偶数だが 4 の倍数とは
/// 限らないので、余りは素朴に回す。
#[expect(clippy::too_many_arguments)]
fn step_row(
    h: &mut [f32],
    vp: &mut [f32],
    b: &[f32],
    c: &[f32],
    x: f32,
    alpha: f32,
    beta: f32,
    gamma: f32,
) -> f32 {
    let (h4, hr) = h.as_chunks_mut::<4>();
    let (v4, vr) = vp.as_chunks_mut::<4>();
    let (b4, br) = b.as_chunks::<4>();
    let (c4, cr) = c.as_chunks::<4>();
    let mut total = step_row4(h4, v4, b4, c4, x, alpha, beta, gamma);
    for i in 0..hr.len().min(vr.len()).min(br.len()).min(cr.len()) {
        let v = x * br[i];
        let hn = alpha * hr[i] + beta * vr[i] + gamma * v;
        hr[i] = hn;
        vr[i] = v;
        total += hn * cr[i];
    }
    total
}

#[cfg(target_arch = "aarch64")]
#[expect(clippy::too_many_arguments)]
fn step_row4(
    h: &mut [[f32; 4]],
    vp: &mut [[f32; 4]],
    b: &[[f32; 4]],
    c: &[[f32; 4]],
    x: f32,
    alpha: f32,
    beta: f32,
    gamma: f32,
) -> f32 {
    use std::arch::aarch64::*;
    let len = h.len().min(vp.len()).min(b.len()).min(c.len());
    // NEON は aarch64 の基本命令なので実行時の判定は要らない。
    // 添字は len 未満に収めているので読み書きは各配列の中に収まる。
    unsafe {
        let (xv, av, bv, gv) = (
            vdupq_n_f32(x),
            vdupq_n_f32(alpha),
            vdupq_n_f32(beta),
            vdupq_n_f32(gamma),
        );
        let mut acc = vdupq_n_f32(0.0);
        for i in 0..len {
            let v = vmulq_f32(xv, vld1q_f32(b[i].as_ptr()));
            let hn = vfmaq_f32(
                vfmaq_f32(
                    vmulq_f32(av, vld1q_f32(h[i].as_ptr())),
                    bv,
                    vld1q_f32(vp[i].as_ptr()),
                ),
                gv,
                v,
            );
            vst1q_f32(h[i].as_mut_ptr(), hn);
            vst1q_f32(vp[i].as_mut_ptr(), v);
            acc = vfmaq_f32(acc, hn, vld1q_f32(c[i].as_ptr()));
        }
        vaddvq_f32(acc)
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[expect(clippy::too_many_arguments)]
fn step_row4(
    h: &mut [[f32; 4]],
    vp: &mut [[f32; 4]],
    b: &[[f32; 4]],
    c: &[[f32; 4]],
    x: f32,
    alpha: f32,
    beta: f32,
    gamma: f32,
) -> f32 {
    let len = h.len().min(vp.len()).min(b.len()).min(c.len());
    let mut acc = [0.0f32; 4];
    for i in 0..len {
        for l in 0..4 {
            let v = x * b[i][l];
            let hn = alpha * h[i][l] + beta * vp[i][l] + gamma * v;
            h[i][l] = hn;
            vp[i][l] = v;
            acc[l] += hn * c[i][l];
        }
    }
    acc[0] + acc[1] + acc[2] + acc[3]
}

/// `dst` (m × n) = `x` (m × k) · `w` (n × k)^T。出力の列（重みの行）をスレッドで分け、
/// 各スレッドは自分の列の塊に全行を掛けて `dst` の自分の列に直接書く。
#[doc(hidden)]
pub fn matmul_t(
    x: &[f32],
    m: usize,
    k: usize,
    w: &[f32],
    n: usize,
    dst: &mut [f32],
    threads: usize,
) {
    assert!(dst.len() >= m * n && w.len() >= n * k && x.len() >= m * k);
    let out = Out {
        ptr: dst.as_mut_ptr(),
        stride: n,
    };
    // 塊は TILE の倍数にして、塊の境目で端数の組を作らない。
    let chunk = n.div_ceil(threads).div_ceil(TILE) * TILE;
    if threads <= 1 || chunk >= n {
        matmul_t_chunk(x, m, k, w, n, out, 0);
        return;
    }
    use rayon::prelude::*;
    w.par_chunks(chunk * k).enumerate().for_each(|(i, wp)| {
        matmul_t_chunk(x, m, k, wp, wp.len() / k, out, i * chunk);
    });
}

/// 行列積の出力先。行の間隔が `stride` の行優先で、スレッドごとに互いに
/// 重ならない列の範囲だけに書くので、同じ出力先を複数のスレッドが持てる。
#[derive(Clone, Copy)]
struct Out {
    ptr: *mut f32,
    stride: usize,
}

// 書く範囲は matmul_t が列で分けており、スレッド間で重ならない。
unsafe impl Send for Out {}
unsafe impl Sync for Out {}

/// 1 つの組で扱う行数と列数。4 × 4 の累算器 16 本と入力・重み各 4 本でレジスタに収まる。
const TILE: usize = 4;

/// `matmul_t` の 1 スレッド分。`w` の `n` 行を `out` の列 `c0..c0 + n` に書く。
/// 行と列を TILE ずつの組に分けて内積を取る。列の組を外側にし、重みの各行は
/// 1 度だけ読む。内側で回る入力の全行は L1 に収まる大きさで、重みの組
/// （4 行 × k）は L1 に留まったまま入力の行の組を順に掛ける。
#[cfg(target_arch = "aarch64")]
fn matmul_t_chunk(x: &[f32], m: usize, k: usize, w: &[f32], n: usize, out: Out, c0: usize) {
    for cb in (0..n).step_by(TILE) {
        let cols = (n - cb).min(TILE);
        for r0 in (0..m).step_by(TILE) {
            let rows = (m - r0).min(TILE);
            let mut acc = [[0.0f32; TILE]; TILE];
            match (rows, cols) {
                (4, 4) => tile::<4, 4>(x, r0, k, w, cb, &mut acc),
                (4, 3) => tile::<4, 3>(x, r0, k, w, cb, &mut acc),
                (4, 2) => tile::<4, 2>(x, r0, k, w, cb, &mut acc),
                (4, 1) => tile::<4, 1>(x, r0, k, w, cb, &mut acc),
                (3, 4) => tile::<3, 4>(x, r0, k, w, cb, &mut acc),
                (3, 3) => tile::<3, 3>(x, r0, k, w, cb, &mut acc),
                (3, 2) => tile::<3, 2>(x, r0, k, w, cb, &mut acc),
                (3, 1) => tile::<3, 1>(x, r0, k, w, cb, &mut acc),
                (2, 4) => tile::<2, 4>(x, r0, k, w, cb, &mut acc),
                (2, 3) => tile::<2, 3>(x, r0, k, w, cb, &mut acc),
                (2, 2) => tile::<2, 2>(x, r0, k, w, cb, &mut acc),
                (2, 1) => tile::<2, 1>(x, r0, k, w, cb, &mut acc),
                (1, 4) => tile::<1, 4>(x, r0, k, w, cb, &mut acc),
                (1, 3) => tile::<1, 3>(x, r0, k, w, cb, &mut acc),
                (1, 2) => tile::<1, 2>(x, r0, k, w, cb, &mut acc),
                (1, 1) => tile::<1, 1>(x, r0, k, w, cb, &mut acc),
                _ => unreachable!("tile size"),
            }
            for (r, row) in acc.iter().enumerate().take(rows) {
                // 書く先は matmul_t が確かめた dst の中で、列 c0 + cb.. は
                // このスレッドの担当。
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        row.as_ptr(),
                        out.ptr.add((r0 + r) * out.stride + c0 + cb),
                        cols,
                    );
                }
            }
        }
    }
}

/// NEON の無い環境では gemm crate（candle の CPU 行列積と同じもの）に任せる。
#[cfg(not(target_arch = "aarch64"))]
fn matmul_t_chunk(x: &[f32], m: usize, k: usize, w: &[f32], n: usize, out: Out, c0: usize) {
    unsafe {
        gemm::gemm(
            m,
            n,
            k,
            out.ptr.add(c0),
            1,
            out.stride as isize,
            false,
            x.as_ptr(),
            1,
            k as isize,
            w.as_ptr(),
            k as isize,
            1,
            0.0,
            1.0,
            false,
            false,
            false,
            gemm::Parallelism::None,
        )
    }
}

/// `x` の行 r0.. R 本と `w` の行 c0.. C 本の内積を `out[r][c]` に書く。
#[cfg(target_arch = "aarch64")]
fn tile<const R: usize, const C: usize>(
    x: &[f32],
    r0: usize,
    k: usize,
    w: &[f32],
    c0: usize,
    out: &mut [[f32; TILE]; TILE],
) {
    use std::arch::aarch64::*;
    let xs: [&[f32]; R] = std::array::from_fn(|r| &x[(r0 + r) * k..(r0 + r + 1) * k]);
    let ws: [&[f32]; C] = std::array::from_fn(|c| &w[(c0 + c) * k..(c0 + c + 1) * k]);
    let k4 = k / 4;
    // NEON は aarch64 の基本命令。添字は k4 * 4 <= k に収めている。
    unsafe {
        let mut acc = [[vdupq_n_f32(0.0); C]; R];
        for i in 0..k4 {
            let wv: [float32x4_t; C] =
                std::array::from_fn(|c| vld1q_f32(ws[c].as_ptr().add(i * 4)));
            for r in 0..R {
                let xv = vld1q_f32(xs[r].as_ptr().add(i * 4));
                for c in 0..C {
                    acc[r][c] = vfmaq_f32(acc[r][c], xv, wv[c]);
                }
            }
        }
        for r in 0..R {
            for c in 0..C {
                let tail: f32 = xs[r][k4 * 4..]
                    .iter()
                    .zip(&ws[c][k4 * 4..])
                    .map(|(a, b)| a * b)
                    .sum();
                out[r][c] = vaddvq_f32(acc[r][c]) + tail;
            }
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let (a4, ar) = a.as_chunks::<4>();
    let (b4, br) = b.as_chunks::<4>();
    let mut acc = [0.0f32; 4];
    for (x, y) in a4.iter().zip(b4) {
        for l in 0..4 {
            acc[l] += x[l] * y[l];
        }
    }
    acc[0] + acc[1] + acc[2] + acc[3] + ar.iter().zip(br).map(|(x, y)| x * y).sum::<f32>()
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// log(1 + exp(x))。candle 側と同じく max(x, 0) + log(1 + exp(-|x|))。
fn softplus(x: f32) -> f32 {
    x.max(0.0) + (1.0 + (-x.abs()).exp()).ln()
}

/// RMS を 1 にする倍率（candle 側の `rms_normalize` と同じ式）。
fn rms_scale(x: &[f32]) -> f32 {
    let ms = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
    1.0 / (ms + 1e-6).sqrt()
}

const A_FLOOR: f32 = 1e-4;

/// 回す角の数 R。公式の rope_fraction = 0.5 と同じく、状態の半分を偶数に丸めた数の組。
fn rope_angles(d_state: usize) -> usize {
    let split = d_state / 2;
    (split - split % 2) / 2
}

/// 公式の heavy_tail_activation: x ≥ 0 なら 1 + x、負なら 1 / (1 − x)。
fn heavy_tail(x: f32) -> f32 {
    if x >= 0.0 { 1.0 + x } else { 1.0 / (1.0 - x) }
}

/// `v` を RMSNorm（重み `norm`、eps 1e-5）して `bias` を足し、先頭 2R 個を隣り合う 2 つずつ
/// R 個の角（その sin と cos）だけ回して `dst` に書く。
fn norm_bias_rotate(
    v: &[f32],
    norm: &[f32],
    bias: &[f32],
    sin: &[f32],
    cos: &[f32],
    dst: &mut [f32],
) {
    let ms = v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32;
    let s = 1.0 / (ms + 1e-5).sqrt();
    for ((d, (x, w)), b) in dst.iter_mut().zip(v.iter().zip(norm)).zip(bias) {
        *d = x * s * w + b;
    }
    for (i, (&sin, &cos)) in sin.iter().zip(cos).enumerate() {
        let (t0, t1) = (dst[2 * i], dst[2 * i + 1]);
        dst[2 * i] = t0 * cos - t1 * sin;
        dst[2 * i + 1] = t0 * sin + t1 * cos;
    }
}

/// 行ごとに RMS を 1 にして重みを掛ける。
fn rms_norm_rows(x: &[f32], weight: &[f32], dst: &mut [f32], d: usize) {
    for (row, out) in x.chunks_exact(d).zip(dst.chunks_exact_mut(d)) {
        let ms = row.iter().map(|v| v * v).sum::<f32>() / d as f32;
        let s = 1.0 / (ms + 1e-6).sqrt();
        for ((o, v), w) in out.iter_mut().zip(row).zip(weight) {
            *o = v * s * w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{random_official_weights, random_weights};

    fn config() -> ModelConfig {
        ModelConfig {
            vocab_size: 10,
            d_model: 16,
            n_layers: 2,
            n_heads: 2,
            head_dim: 8,
            d_state: 4,
            mlp_dim: 32,
        }
    }

    fn infer() -> Infer {
        Infer::new(config(), &random_weights(&config(), 1)).unwrap()
    }

    /// 公式の式の推論経路。回す角が 1 組以上になるよう d_state を 8 にする。
    fn official() -> Infer {
        let cfg = ModelConfig {
            d_state: 8,
            ..config()
        };
        Infer::new(cfg.clone(), &random_official_weights(&cfg, 1)).unwrap()
    }

    #[test]
    fn 重みの名前で式を選ぶ() {
        assert_eq!(infer().kind, MixerKind::Legacy);
        assert_eq!(official().kind, MixerKind::Official);
    }

    #[test]
    fn 公式の式でも正規化され_続きの読みと作り直した状態が一度に読んだのと同じ() {
        let infer = official();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let whole = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids,
        }]);
        for pos in 0..ids.len() {
            let total: f32 = log_probs(&infer, &whole, pos).iter().map(|p| p.exp()).sum();
            assert!((total - 1.0).abs() < 1e-4, "pos={pos} total={total}");
        }
        let head = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids[..3],
        }]);
        let tail = infer.read(&[Chain {
            state: &head.states[0],
            ids: &ids[3..],
        }]);
        for pos in 0..3 {
            assert_close(
                &log_probs(&infer, &tail, pos),
                &log_probs(&infer, &whole, 3 + pos),
                1e-4,
            );
        }
        let stride = infer.cfg.n_layers * infer.proj_width();
        let mut state = infer.init_state();
        infer.rescan(&mut state, &whole.proj[..3 * stride]);
        assert_close(&state, &head.states[0], 1e-5);
    }

    #[test]
    fn 公式の式でも_int8_は_f32_に近い() {
        let (f, q) = (official(), official().int8());
        let ids = [0u32, 3, 4, 5, 6, 1];
        let read = |i: &Infer| {
            i.read(&[Chain {
                state: &i.init_state(),
                ids: &ids,
            }])
        };
        let (rf, rq) = (read(&f), read(&q));
        for pos in 0..ids.len() {
            assert_close(&log_probs(&f, &rf, pos), &log_probs(&q, &rq, pos), 0.1);
        }
    }

    fn log_probs(infer: &Infer, read: &Read, pos: usize) -> Vec<f32> {
        let d = infer.cfg.d_model;
        (0..infer.cfg.vocab_size as u32)
            .map(|id| infer.log_prob(&read.hidden[pos * d..(pos + 1) * d], read.lse[pos], id))
            .collect()
    }

    fn assert_close(a: &[f32], b: &[f32], tol: f32) {
        let diff = a
            .iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f32::max);
        assert!(diff < tol, "diff={diff}\n{a:?}\n{b:?}");
    }

    #[test]
    fn 公式の状態の行は式どおりに進み内積を返す() {
        // SIMD の幅の倍数と端数の d_state、4 行の組の端数の行を含める。
        for (p, n) in [(13, 32), (8, 16), (5, 6)] {
            let v = |len: usize, seed: u32| -> Vec<f32> {
                (0..len as u32)
                    .map(|i| ((i * 37 + seed * 11) % 23) as f32 / 23.0 - 0.5)
                    .collect()
            };
            let (k_prev, k, q) = (v(n, 1), v(n, 2), v(n, 3));
            let (x_prev, x) = (v(p, 4), v(p, 5));
            let (alpha, beta, gamma) = (0.9, 0.3, 0.7);
            let mut hs = v(p * n, 6);
            let mut want_h = hs.clone();
            let mut want = vec![0.0f32; p];
            for pi in 0..p {
                for i in 0..n {
                    let h = alpha * want_h[pi * n + i]
                        + beta * x_prev[pi] * k_prev[i]
                        + gamma * x[pi] * k[i];
                    want_h[pi * n + i] = h;
                    want[pi] += h * q[i];
                }
            }
            let step = OfficialStep {
                k_prev: &k_prev,
                k: &k,
                q: &q,
                x_prev: &x_prev,
                x: &x,
                alpha,
                beta,
                gamma,
            };
            let mut got = vec![0.0f32; p];
            official_rows(&mut hs, &step, &mut got);
            assert_close(&hs, &want_h, 1e-6);
            assert_close(&got, &want, 1e-5);
        }
    }

    #[test]
    fn 各位置の対数確率は正規化されている() {
        let infer = infer();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let read = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids,
        }]);
        for pos in 0..ids.len() {
            let total: f32 = log_probs(&infer, &read, pos).iter().map(|p| p.exp()).sum();
            assert!((total - 1.0).abs() < 1e-4, "pos={pos} total={total}");
        }
    }

    #[test]
    fn int8_にしても対数確率は_f32_に近く正規化されている() {
        let f32_infer = infer();
        let int8_infer = infer().int8();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let read = |i: &Infer| {
            i.read(&[Chain {
                state: &i.init_state(),
                ids: &ids,
            }])
        };
        let (rf, rq) = (read(&f32_infer), read(&int8_infer));
        for pos in 0..ids.len() {
            let (pf, pq) = (
                log_probs(&f32_infer, &rf, pos),
                log_probs(&int8_infer, &rq, pos),
            );
            // d_model 16 の小さなモデルでは内積の項が少なく、量子化の誤差が相対的に大きい。
            assert_close(&pf, &pq, 0.1);
            let total: f32 = pq.iter().map(|p| p.exp()).sum();
            assert!((total - 1.0).abs() < 1e-4, "pos={pos} total={total}");
        }
    }

    #[test]
    fn 量子化しておいた出力からの対数確率は都度の値と同じ() {
        for infer in [infer(), infer().int8()] {
            let ids = [0u32, 3, 4, 5, 6, 1];
            let read = infer.read(&[Chain {
                state: &infer.init_state(),
                ids: &ids,
            }]);
            let d = infer.cfg.d_model;
            for pos in 0..ids.len() {
                let hidden = &read.hidden[pos * d..(pos + 1) * d];
                let input = infer.head_input(hidden);
                for id in 0..infer.cfg.vocab_size as u32 {
                    assert_eq!(
                        infer.log_prob_input(&input, hidden, read.lse[pos], id),
                        infer.log_prob(hidden, read.lse[pos], id)
                    );
                }
            }
        }
    }

    #[test]
    fn int8_でも出力層を動かすと正解が上がり正規化は保たれる() {
        let infer = infer().int8();
        let ids = [0u32, 3, 4, 5];
        let read = || {
            infer.read(&[Chain {
                state: &infer.init_state(),
                ids: &ids,
            }])
        };
        let d = infer.cfg.d_model;
        let before = read();
        let nll = |r: &Read| -> f32 {
            (0..3)
                .map(|p| -log_probs(&infer, r, p)[ids[p + 1] as usize])
                .sum()
        };
        infer.adapt(&before.hidden[..3 * d], &ids[1..], 0.05, Plastic::Head);
        let after = read();
        assert!(nll(&after) < nll(&before));
        for pos in 0..ids.len() {
            let total: f32 = log_probs(&infer, &after, pos).iter().map(|p| p.exp()).sum();
            assert!((total - 1.0).abs() < 1e-4, "pos={pos} total={total}");
        }
    }

    #[test]
    fn 引き戻す先を決めると動かし続けても元の重みの近くに留まる() {
        let ids = [0u32, 3, 4, 5];
        let drift = |strength: f32| -> f32 {
            let infer = infer();
            let original = infer.head_weights();
            infer.set_anchor(&original, strength);
            let d = infer.cfg.d_model;
            for _ in 0..200 {
                let read = infer.read(&[Chain {
                    state: &infer.init_state(),
                    ids: &ids,
                }]);
                infer.adapt(&read.hidden[..3 * d], &ids[1..], 0.05, Plastic::Head);
            }
            let now = infer.head_weights();
            now[0]
                .2
                .iter()
                .zip(&original[0].2)
                .map(|(a, b)| (a - b) * (a - b))
                .sum()
        };
        let free = drift(0.0);
        let anchored = drift(3.0);
        assert!(anchored < free * 0.5, "anchored={anchored} free={free}");
        assert!(anchored > 0.0);
    }

    #[test]
    fn 親の状態から続けた連鎖も一度に読んだのと同じ() {
        let infer = infer();
        let head = [0u32, 3, 4];
        let first = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &head,
        }]);
        let tails = [[5u32, 6, 1], [7, 8, 2]];
        let read = infer.read(&[
            Chain {
                state: &first.states[0],
                ids: &tails[0],
            },
            Chain {
                state: &first.states[0],
                ids: &tails[1],
            },
        ]);
        for (c, tail) in tails.iter().enumerate() {
            let whole: Vec<u32> = head.iter().chain(tail).copied().collect();
            let expected = infer.read(&[Chain {
                state: &infer.init_state(),
                ids: &whole,
            }]);
            for pos in 0..tail.len() {
                assert_close(
                    &log_probs(&infer, &read, c * tail.len() + pos),
                    &log_probs(&infer, &expected, head.len() + pos),
                    1e-4,
                );
            }
        }
    }

    /// 1 本を読んで、各位置の hidden と次の id（正解）の組を作る。
    fn teacher(infer: &Infer, ids: &[u32]) -> (Read, Vec<u32>) {
        let read = infer.read(&[Chain {
            state: &infer.init_state(),
            ids,
        }]);
        (read, ids[1..].to_vec())
    }

    fn target_nll(infer: &Infer, hidden: &[f32], targets: &[u32]) -> f64 {
        let read_lse = |h: &[f32]| {
            let mut logits = vec![0.0; infer.cfg.vocab_size];
            infer.logits(h, 1, &mut logits);
            simd::log_sum_exp(&logits)
        };
        let d = infer.cfg.d_model;
        targets
            .iter()
            .enumerate()
            .map(|(r, &t)| {
                let h = &hidden[r * d..(r + 1) * d];
                -f64::from(infer.log_prob(h, read_lse(h), t))
            })
            .sum()
    }

    #[test]
    fn 出力層を動かすと正解の負の対数尤度が下がる() {
        let infer = infer();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let (read, targets) = teacher(&infer, &ids);
        let hidden = &read.hidden[..targets.len() * infer.cfg.d_model];
        let before = target_nll(&infer, hidden, &targets);
        let reported = infer.adapt(hidden, &targets, 0.05, Plastic::Head);
        assert!((reported - before).abs() < 1e-3, "{reported} vs {before}");
        let after = target_nll(&infer, hidden, &targets);
        assert!(after < before, "{after} >= {before}");
        // 同じ hidden の再読みでも正規化は保たれる。
        let read2 = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids,
        }]);
        let total: f32 = log_probs(&infer, &read2, 0).iter().map(|p| p.exp()).sum();
        assert!((total - 1.0).abs() < 1e-4);
    }

    #[test]
    fn bias_だけ動かすと重みは変わらず正解は上がる() {
        let infer = infer();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let (read, targets) = teacher(&infer, &ids);
        let hidden = &read.hidden[..targets.len() * infer.cfg.d_model];
        let weight_before = infer.head.read().unwrap().weight.clone();
        let before = target_nll(&infer, hidden, &targets);
        infer.adapt(hidden, &targets, 0.5, Plastic::Bias);
        assert_eq!(infer.head.read().unwrap().weight, weight_before);
        assert!(target_nll(&infer, hidden, &targets) < before);
    }

    #[test]
    fn 動かした出力層は重みとして取り出して組み直せる() {
        let infer = infer();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let (read, targets) = teacher(&infer, &ids);
        let hidden = &read.hidden[..targets.len() * infer.cfg.d_model];
        infer.adapt(hidden, &targets, 0.1, Plastic::Head);
        let mut weights = random_weights(&config(), 1);
        weights.retain(|(n, _, _)| n != "head.weight");
        weights.extend(infer.head_weights());
        let rebuilt = Infer::new(config(), &weights).unwrap();
        let (r1, r2) = (
            infer.read(&[Chain {
                state: &infer.init_state(),
                ids: &ids,
            }]),
            rebuilt.read(&[Chain {
                state: &rebuilt.init_state(),
                ids: &ids,
            }]),
        );
        for pos in 0..ids.len() {
            assert_close(
                &log_probs(&infer, &r1, pos),
                &log_probs(&rebuilt, &r2, pos),
                1e-6,
            );
        }
    }

    #[test]
    fn head_bias_が無いファイルは零として読む() {
        let infer = infer();
        assert!(infer.head.read().unwrap().bias.iter().all(|b| *b == 0.0));
        let mut weights = random_weights(&config(), 1);
        weights.push(("head.bias".into(), vec![10], vec![1.0; 10]));
        let biased = Infer::new(config(), &weights).unwrap();
        // 全語に同じ bias を足しても確率は変わらない。
        let ids = [0u32, 3, 4];
        let r1 = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids,
        }]);
        let r2 = biased.read(&[Chain {
            state: &biased.init_state(),
            ids: &ids,
        }]);
        assert_close(
            &log_probs(&infer, &r1, 2),
            &log_probs(&biased, &r2, 2),
            1e-5,
        );
        assert!((r2.lse[2] - r1.lse[2] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn 係数から作り直した途中の状態は読んだ状態と同じ() {
        let infer = infer();
        let ids = [0u32, 3, 4, 5, 6, 1];
        let whole = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids,
        }]);
        let part = infer.read(&[Chain {
            state: &infer.init_state(),
            ids: &ids[..3],
        }]);
        let stride = infer.cfg.n_layers * infer.proj_width();
        let mut state = infer.init_state();
        infer.rescan(&mut state, &whole.proj[..3 * stride]);
        assert_close(&state, &part.states[0], 1e-5);
    }
}
