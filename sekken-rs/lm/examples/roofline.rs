//! 採点経路のルーフライン計測。天井（FMA のピークと流し読みの帯域。x86_64 では
//! `vpdpbusd` の int8 のピークも）と、行列積・forward の実測を同じ機械で出す。
//!
//! 使い方: `cargo run --release -p sekken-lm --example roofline -- lm.zst [threads]`
//! int8 の行列積（`Infer::int8`、aarch64 では dot product 命令）も同じ形で出す。

use std::time::Instant;

use sekken_lm::file::SavedModel;
use sekken_lm::infer::{Chain, Infer, matmul_t};
use sekken_lm::quant::{QMatrix, matmul_q};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("lm.zst");
    let threads: usize = args
        .next()
        .map(|s| s.parse().unwrap())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()));
    let saved =
        SavedModel::load(std::io::BufReader::new(std::fs::File::open(&path).unwrap())).unwrap();
    let cfg = saved.config.clone();
    println!("config: {cfg:?} threads={threads}");
    let total: usize = saved.weights.iter().map(|(_, _, v)| v.len()).sum();
    println!("params={} bytes={:.1}MB", total, total as f64 * 4.0 / 1e6);
    for (name, shape, v) in &saved.weights {
        if v.len() >= 1 << 16 {
            println!("  {name} {shape:?} {:.2}MB", v.len() as f64 * 4.0 / 1e6);
        }
    }

    peak_fma(1);
    peak_fma(threads);
    peak_int8(1);
    peak_int8(threads);
    for &mb in BANDWIDTH_MB {
        bandwidth(mb, 1);
        bandwidth(mb, threads);
    }

    let infer = Infer::new(cfg.clone(), &saved.weights)
        .unwrap()
        .with_threads(threads);
    let rows_list = [1usize, 2, 3, 4, 8, 16, 21, 24, 32, 64];
    let shapes: Vec<(&str, usize, usize)> = {
        let d = cfg.d_model;
        let w = infer.proj_width();
        let inner = cfg.n_heads * cfg.head_dim;
        vec![
            ("in_proj", w, d),
            ("out_proj", d, inner),
            ("gate", cfg.mlp_dim, d),
            ("down", d, cfg.mlp_dim),
            ("head", cfg.vocab_size, d),
        ]
    };
    println!("\n== matmul_t (n × k) per rows: ms, GFLOPS, weight GB/s");
    for &(name, n, k) in &shapes {
        let w: Vec<f32> = (0..n * k).map(|i| (i % 7) as f32 * 0.1).collect();
        for &m in &rows_list {
            let x: Vec<f32> = (0..m * k).map(|i| (i % 5) as f32 * 0.1).collect();
            let mut dst = vec![0.0f32; m * n];
            let t = bench(|| matmul_t(&x, m, k, &w, n, &mut dst, threads));
            let flop = 2.0 * m as f64 * n as f64 * k as f64;
            println!(
                "{name:8} n={n:5} k={k:4} rows={m:3} {:.4}ms {:6.1}GFLOPS {:5.1}GB/s",
                t * 1e3,
                flop / t / 1e9,
                (n * k * 4) as f64 / t / 1e9
            );
        }
    }

    println!(
        "\n== matmul_q int8 (n × k) per rows: ms, GOPS, speedup over f32 (kernel={:?})",
        sekken_lm::quant::kernel()
    );
    for &(name, n, k) in &shapes {
        let w: Vec<f32> = (0..n * k).map(|i| (i % 7) as f32 * 0.1).collect();
        let q = QMatrix::new(&w, n, k);
        for &m in &rows_list {
            let x: Vec<f32> = (0..m * k).map(|i| (i % 5) as f32 * 0.1).collect();
            let mut dst = vec![0.0f32; m * n];
            let tf = bench(|| matmul_t(&x, m, k, &w, n, &mut dst, threads));
            let tq = bench(|| matmul_q(&x, m, &q, &mut dst, threads));
            let op = 2.0 * m as f64 * n as f64 * k as f64;
            println!(
                "{name:8} n={n:5} k={k:4} rows={m:3} {:.4}ms {:6.1}GOPS x{:.2}",
                tq * 1e3,
                op / tq / 1e9,
                tf / tq
            );
        }
    }

    println!("\n== read(): total ms and per-row; weight bytes / total as GB/s");
    let state = infer.init_state();
    for &m in &rows_list {
        let ids: Vec<u32> = (0..m as u32).map(|i| i % cfg.vocab_size as u32).collect();
        let t = bench(|| {
            infer.read(&[Chain {
                state: &state,
                ids: &ids,
            }]);
        });
        let flop = 2.0 * m as f64 * total as f64;
        println!(
            "rows={m:3} {:.4}ms {:.4}ms/row {:6.1}GFLOPS(param) {:5.1}GB/s(weights once)",
            t * 1e3,
            t * 1e3 / m as f64,
            flop / t / 1e9,
            (total * 4) as f64 / t / 1e9
        );
    }
    println!("\n== read() int8: total ms and per-row, speedup over f32");
    let int8 = Infer::new(cfg.clone(), &saved.weights)
        .unwrap()
        .with_threads(threads)
        .int8();
    for &m in &rows_list {
        let ids: Vec<u32> = (0..m as u32).map(|i| i % cfg.vocab_size as u32).collect();
        let chain = |i: &Infer| {
            i.read(&[Chain {
                state: &state,
                ids: &ids,
            }]);
        };
        let tf = bench(|| chain(&infer));
        let tq = bench(|| chain(&int8));
        println!(
            "rows={m:3} {:.4}ms {:.4}ms/row x{:.2}",
            tq * 1e3,
            tq * 1e3 / m as f64,
            tf / tq
        );
    }
    let ids: Vec<u32> = (0..21u32).collect();
    let read = infer.read(&[Chain {
        state: &state,
        ids: &ids,
    }]);
    let stride = cfg.n_layers * infer.proj_width();
    let mut st = infer.init_state();
    let t = bench(|| infer.rescan(&mut st, &read.proj[..21 * stride]));
    println!(
        "rescan 21 positions: {:.4}ms ({:.4}ms/pos)",
        t * 1e3,
        t * 1e3 / 21.0
    );
}

/// 流し読みの帯域を測る配列の大きさ（MB）。キャッシュに載る大きさと載らない大きさを選ぶ。
/// x86_64 は L3 が 16 MB ほどの CPU を見て、載る側に 8 MB を足す。
#[cfg(not(target_arch = "x86_64"))]
const BANDWIDTH_MB: &[usize] = &[16, 64, 256];
#[cfg(target_arch = "x86_64")]
const BANDWIDTH_MB: &[usize] = &[8, 16, 64, 256];

fn bench(mut f: impl FnMut()) -> f64 {
    f();
    let mut best = f64::INFINITY;
    for _ in 0..5 {
        let n = 5;
        let t = Instant::now();
        for _ in 0..n {
            f();
        }
        best = best.min(t.elapsed().as_secs_f64() / n as f64);
    }
    best
}

/// レジスタだけで FMA を回し、演算の天井を測る。
#[cfg(target_arch = "aarch64")]
fn peak_fma(threads: usize) {
    use std::arch::aarch64::*;
    let iters = 50_000_000u64;
    let run = || unsafe {
        let mut acc = [vdupq_n_f32(0.0); 16];
        let a = vdupq_n_f32(1.000001);
        let b = vdupq_n_f32(0.999999);
        for _ in 0..iters {
            for v in acc.iter_mut() {
                *v = vfmaq_f32(*v, a, b);
            }
        }
        acc.iter().map(|v| vaddvq_f32(*v)).sum::<f32>()
    };
    let t = Instant::now();
    let sink: f32 = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads).map(|_| s.spawn(run)).collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    let el = t.elapsed().as_secs_f64();
    let flop = iters as f64 * 16.0 * 4.0 * 2.0 * threads as f64;
    println!(
        "peak fma threads={threads}: {:.1} GFLOPS ({:.2} GFLOPS/thread, sink={sink:e})",
        flop / el / 1e9,
        flop / el / 1e9 / threads as f64
    );
}

/// `threads` 本で `run` を同時に回し、全体の秒数と `run` の戻り値の和を返す。
#[cfg(target_arch = "x86_64")]
fn spawn_all(threads: usize, run: impl Fn() -> f32 + Sync) -> (f64, f32) {
    let t = Instant::now();
    let sink: f32 = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads).map(|_| s.spawn(&run)).collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    (t.elapsed().as_secs_f64(), sink)
}

/// x86_64 は 512 bit と 256 bit の両方を測る。512 bit を 256 bit 2 回で処理する
/// コアもあり、幅が倍でも演算の天井が倍とは限らない。
#[cfg(target_arch = "x86_64")]
fn peak_fma(threads: usize) {
    use std::arch::x86_64::*;
    let iters = 50_000_000u64;
    if is_x86_feature_detected!("avx512f") {
        #[target_feature(enable = "avx512f")]
        fn run(iters: u64) -> f32 {
            let mut acc = [_mm512_set1_ps(0.0); 16];
            let a = _mm512_set1_ps(1.000001);
            let b = _mm512_set1_ps(0.999999);
            for _ in 0..iters {
                for v in acc.iter_mut() {
                    *v = _mm512_fmadd_ps(*v, a, b);
                }
            }
            acc.iter().map(|&v| _mm512_reduce_add_ps(v)).sum()
        }
        // avx512f は上で確かめた。
        let (el, sink) = spawn_all(threads, || unsafe { run(iters) });
        print_peak(
            "fma avx512",
            threads,
            iters as f64 * 16.0 * 16.0 * 2.0,
            el,
            sink,
        );
    }
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        #[target_feature(enable = "avx2,fma")]
        fn run(iters: u64) -> f32 {
            // AVX2 の ymm は 16 本なので、累算器を 12 本にして a・b と合わせて載せる。
            let mut acc = [_mm256_set1_ps(0.0); 12];
            let a = _mm256_set1_ps(1.000001);
            let b = _mm256_set1_ps(0.999999);
            for _ in 0..iters {
                for v in acc.iter_mut() {
                    *v = _mm256_fmadd_ps(*v, a, b);
                }
            }
            let mut lanes = [0.0f32; 8];
            acc.iter()
                .map(|&v| {
                    // lanes は 8 要素。
                    unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), v) };
                    lanes.iter().sum::<f32>()
                })
                .sum()
        }
        // avx2 と fma は上で確かめた。
        let (el, sink) = spawn_all(threads, || unsafe { run(iters) });
        print_peak(
            "fma avx2",
            threads,
            iters as f64 * 12.0 * 8.0 * 2.0,
            el,
            sink,
        );
    }
}

/// レジスタだけで `vpdpbusd` を回し、int8 の積和の天井を測る。1 命令は 4 個の積と和を
/// レーンごとに取るので、512 bit で 128 演算、256 bit で 64 演算と数える。
#[cfg(target_arch = "x86_64")]
fn peak_int8(threads: usize) {
    use std::arch::x86_64::*;
    let iters = 50_000_000u64;
    if is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512vnni") {
        #[target_feature(enable = "avx512f,avx512vnni")]
        fn run(iters: u64) -> f32 {
            let mut acc = [_mm512_setzero_si512(); 16];
            let a = _mm512_set1_epi8(1);
            let b = _mm512_set1_epi8(-1);
            for _ in 0..iters {
                for v in acc.iter_mut() {
                    *v = _mm512_dpbusd_epi32(*v, a, b);
                }
            }
            acc.iter().map(|&v| _mm512_reduce_add_epi32(v) as f32).sum()
        }
        // avx512f と avx512vnni は上で確かめた。
        let (el, sink) = spawn_all(threads, || unsafe { run(iters) });
        print_peak(
            "int8 avx512vnni",
            threads,
            iters as f64 * 16.0 * 128.0,
            el,
            sink,
        );
    }
    if is_x86_feature_detected!("avx512vl") && is_x86_feature_detected!("avx512vnni") {
        #[target_feature(enable = "avx512vl,avx512vnni")]
        fn run(iters: u64) -> f32 {
            let mut acc = [_mm256_setzero_si256(); 16];
            let a = _mm256_set1_epi8(1);
            let b = _mm256_set1_epi8(-1);
            for _ in 0..iters {
                for v in acc.iter_mut() {
                    *v = _mm256_dpbusd_epi32(*v, a, b);
                }
            }
            let mut lanes = [0i32; 8];
            acc.iter()
                .map(|&v| {
                    // lanes は 8 要素。
                    unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast(), v) };
                    lanes.iter().sum::<i32>() as f32
                })
                .sum()
        }
        // avx512vl と avx512vnni は上で確かめた。
        let (el, sink) = spawn_all(threads, || unsafe { run(iters) });
        print_peak(
            "int8 vnni256",
            threads,
            iters as f64 * 16.0 * 64.0,
            el,
            sink,
        );
    }
}

#[cfg(target_arch = "x86_64")]
fn print_peak(name: &str, threads: usize, ops_per_thread: f64, el: f64, sink: f32) {
    let ops = ops_per_thread * threads as f64;
    println!(
        "peak {name} threads={threads}: {:.1} GOPS ({:.2} GOPS/thread, sink={sink:e})",
        ops / el / 1e9,
        ops / el / 1e9 / threads as f64
    );
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn peak_fma(_threads: usize) {
    println!("peak fma: NEON の無い環境では測らない");
}

#[cfg(not(target_arch = "x86_64"))]
fn peak_int8(_threads: usize) {}

/// `mb` MB の配列を繰り返し流し読みし、帯域を測る。
#[cfg(target_arch = "aarch64")]
fn bandwidth(mb: usize, threads: usize) {
    use std::arch::aarch64::*;
    let len = mb * 1_000_000 / 4;
    let buf: Vec<f32> = (0..len).map(|i| (i % 13) as f32).collect();
    let passes = (2000 / mb).max(4);
    let chunk = len / threads;
    let t = Instant::now();
    let sink: f32 = std::thread::scope(|s| {
        let hs: Vec<_> = buf
            .chunks(chunk)
            .map(|c| {
                s.spawn(move || unsafe {
                    let mut acc = [vdupq_n_f32(0.0); 4];
                    for _ in 0..passes {
                        let (c4, _) = c.as_chunks::<16>();
                        for blk in c4 {
                            for (j, a) in acc.iter_mut().enumerate() {
                                *a = vaddq_f32(*a, vld1q_f32(blk.as_ptr().add(j * 4)));
                            }
                        }
                    }
                    acc.iter().map(|v| vaddvq_f32(*v)).sum::<f32>()
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    let el = t.elapsed().as_secs_f64();
    println!(
        "bandwidth {mb}MB threads={threads}: {:.1} GB/s (sink={sink:e})",
        (len * 4 * passes) as f64 / el / 1e9
    );
}

/// `mb` MB の配列を繰り返し流し読みし、帯域を測る。
#[cfg(target_arch = "x86_64")]
fn bandwidth(mb: usize, threads: usize) {
    use std::arch::x86_64::*;
    if !is_x86_feature_detected!("avx2") {
        println!("bandwidth: AVX2 の無い環境では測らない");
        return;
    }
    #[target_feature(enable = "avx2")]
    fn sum(c: &[f32], passes: usize) -> f32 {
        let mut acc = [_mm256_setzero_ps(); 4];
        for _ in 0..passes {
            let (c32, _) = c.as_chunks::<32>();
            for blk in c32 {
                for (j, a) in acc.iter_mut().enumerate() {
                    // blk は 32 要素。
                    *a = _mm256_add_ps(*a, unsafe { _mm256_loadu_ps(blk.as_ptr().add(j * 8)) });
                }
            }
        }
        let mut lanes = [0.0f32; 8];
        acc.iter()
            .map(|&v| {
                // lanes は 8 要素。
                unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), v) };
                lanes.iter().sum::<f32>()
            })
            .sum()
    }
    let len = mb * 1_000_000 / 4;
    let buf: Vec<f32> = (0..len).map(|i| (i % 13) as f32).collect();
    let passes = (2000 / mb).max(4);
    let chunk = len / threads;
    let t = Instant::now();
    let sink: f32 = std::thread::scope(|s| {
        let hs: Vec<_> = buf
            .chunks(chunk)
            // avx2 は上で確かめた。
            .map(|c| s.spawn(move || unsafe { sum(c, passes) }))
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).sum()
    });
    let el = t.elapsed().as_secs_f64();
    println!(
        "bandwidth {mb}MB threads={threads}: {:.1} GB/s (sink={sink:e})",
        (len * 4 * passes) as f64 / el / 1e9
    );
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn bandwidth(_mb: usize, _threads: usize) {
    println!("bandwidth: NEON の無い環境では測らない");
}
