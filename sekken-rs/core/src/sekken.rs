//! 入力から変換候補列までを束ねる入口。

use crate::candidates::{Candidate, affected_by, candidates_at, homophones};
use crate::dictionary::Dictionary;
use crate::input::{Input, Kind, Piece};
use crate::kana::hira2kata;
use crate::lattice::{Constraint, Lattice, Search, Weights};
use crate::scorer::Scorer;
use crate::speculate::Speculator;

pub struct Sekken<S: Scorer> {
    pub dict: Dictionary,
    /// 使う本人が登録した語。送りなしの見出しだけを持ち、`dict` より先に引く。
    pub user: Dictionary,
    pub scorer: S,
    /// 格子の候補に付ける順位とかなのコストの重み。
    pub weights: Weights,
    /// 検証器の提案で格子を再探索する。変換の方式はこれだけ。
    pub speculator: Speculator,
}

impl<S: Scorer> Sekken<S> {
    fn lattice(&self, pieces: &[Piece]) -> Lattice {
        Lattice {
            weights: self.weights,
            candidates: (0..pieces.len())
                .map(|i| candidates_at(&self.dict, &self.user, pieces, i))
                .collect(),
        }
    }

    /// 読みの候補を持つ区間を、前から順に、入力全体の格子の 1 位のコストが最も小さく
    /// なる候補に置き換える。読みごとに検証器まで通すと候補の数だけ打鍵が遅くなり、
    /// 打ち間違いを直した読みの選び分けは格子のコストだけでも検証器を通すより外れない。
    ///
    /// 読みで変わるのは区間 i の前後の候補だけなので、それより前の探索とほかの区間の
    /// 候補は読みの候補の間で使い回し、変わる区間から後ろだけを候補ごとに探索する。
    pub fn resolve(&self, input: &Input) -> Input {
        let mut pieces = input.pieces.clone();
        let n = pieces.len();
        for i in 0..n {
            let alternatives = std::mem::take(&mut pieces[i].alternatives);
            if alternatives.is_empty() {
                continue;
            }
            let affected = affected_by(i, n);
            let fixed: Vec<Vec<Candidate>> = (0..n)
                .map(|j| {
                    if affected.contains(&j) {
                        Vec::new()
                    } else {
                        candidates_at(&self.dict, &self.user, &pieces, j)
                    }
                })
                .collect();
            let varied: Vec<(String, Vec<Vec<Candidate>>)> = alternatives
                .into_iter()
                .map(|text| {
                    pieces[i].text = text.clone();
                    let cands = affected
                        .clone()
                        .map(|j| candidates_at(&self.dict, &self.user, &pieces, j))
                        .collect();
                    (text, cands)
                })
                .collect();
            let mut search = Search::new(self.weights, &self.scorer);
            for cands in &fixed[..affected.start] {
                search.push(cands);
            }
            let mut prefix = search.begin(n, 1);
            search.advance(&mut prefix, affected.start, &Constraint::default());
            let mut best: Option<(&String, f64)> = None;
            for (text, cands) in &varied {
                search.truncate(affected.start);
                for cands in cands.iter().chain(&fixed[affected.end..]) {
                    search.push(cands);
                }
                let mut forward = prefix.clone();
                search.advance(&mut forward, n, &Constraint::default());
                if let Some(path) = search.finish(forward, 1).first()
                    && best.is_none_or(|(_, cost)| path.cost.total_cmp(&cost).is_lt())
                {
                    best = Some((text, path.cost));
                }
            }
            pieces[i].text = match best {
                Some((text, _)) => text.clone(),
                None => input.pieces[i].text.clone(),
            };
        }
        Input::new(pieces)
    }

    /// 入力を変換し、良い順に最大 `top_n` 個の文字列を返す。
    pub fn henkan(&self, input: &Input, top_n: usize) -> Vec<String> {
        self.henkan_marked(input, top_n)
            .into_iter()
            .map(|m| m.text)
            .collect()
    }

    /// `henkan` と同じ候補を、各区間の頭の位置と種類を付けて返す。
    pub fn henkan_marked(&self, input: &Input, top_n: usize) -> Vec<Marked> {
        let input = &self.resolve(input);
        // 先頭の変換しない区間は格子に入れず、文頭のかなとして候補に前置する。ただし変換する区間の
        // 直前の数字の literal は、数値変換（`'3;tu` の 三つ）で書き換えるので格子に入れる。
        let mut head_len = input
            .pieces
            .iter()
            .take_while(|p| !p.kind.converts())
            .count();
        if head_len > 0
            && head_len < input.pieces.len()
            && input.pieces[head_len - 1].kind == crate::input::Kind::Literal
            && input.pieces[head_len - 1]
                .text
                .bytes()
                .all(|b| b.is_ascii_digit())
        {
            head_len -= 1;
        }
        let head = Marked::join(
            input.pieces[..head_len]
                .iter()
                .map(|p| (p.text.as_str(), p.kind)),
        );
        let pieces = &input.pieces[head_len..];
        if pieces.is_empty() {
            let kata = hira2kata(&head.text);
            return if kata == head.text {
                vec![head]
            } else {
                let marks = head.marks.clone();
                vec![head, Marked { text: kata, marks }]
            };
        }
        let along = |path: &crate::lattice::Path| {
            head.then(&Marked::along(pieces, &path.surfaces, &path.spans))
        };
        let reading = input.reading();
        let lattice = self.lattice(pieces);
        let decoded = self
            .speculator
            .decode(&lattice, &self.scorer, &reading, &head.text, top_n);
        let mut result: Vec<Marked> = decoded.scored.iter().map(along).collect();
        // 反復で得た経路だけでは足りないので、残りは格子の順位で埋める。
        for path in &decoded.lattice {
            let m = along(path);
            if !result.iter().any(|r| r.text == m.text) {
                result.push(m);
            }
        }
        result.truncate(top_n);
        // 辞書を引く区間が 1 つだけの語は、上位の後ろにその読みの同音語をすべて続ける。文の候補は上位だけで、
        // 同音語の多い読みの後ろの語に届かないので、外れた語を 1 語だけ打ち直して選べるようにする。
        if let [piece] = pieces
            && piece.kind == crate::input::Kind::Convert
        {
            for surface in homophones(&self.dict, &self.user, &piece.text) {
                let m = head.then(&Marked::join([(surface.as_str(), piece.kind)]));
                if !result.iter().any(|r| r.text == m.text) {
                    result.push(m);
                }
            }
        }
        result
    }
}

/// 候補の文字列のうち、1 つの区間（まとめた区間なら頭の区間）が始まる位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    /// 候補の先頭からの文字数。エディタが文字単位で添字を引くので byte で数えない。
    pub at: usize,
    pub kind: Kind,
}

/// 区間の頭の印を付けた候補。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marked {
    pub text: String,
    pub marks: Vec<Mark>,
}

impl Marked {
    /// 区間ごとの (表層, 種類) をつなぐ。先頭のかなは区間を始めないので印を持たない。
    fn join<'a>(parts: impl IntoIterator<Item = (&'a str, Kind)>) -> Marked {
        let mut text = String::new();
        let mut marks = Vec::new();
        let mut at = 0;
        for (surface, kind) in parts {
            if kind != Kind::Kana {
                marks.push(Mark { at, kind });
            }
            at += surface.chars().count();
            text.push_str(surface);
        }
        Marked { text, marks }
    }

    /// 格子の経路の表層を、各候補が消費した区間の頭の種類でつなぐ。
    fn along(pieces: &[Piece], surfaces: &[String], spans: &[usize]) -> Marked {
        let mut index = 0;
        Marked::join(surfaces.iter().zip(spans).map(|(surface, span)| {
            let kind = pieces[index].kind;
            index += span;
            (surface.as_str(), kind)
        }))
    }

    /// 後ろに `rest` を続ける。
    fn then(&self, rest: &Marked) -> Marked {
        let offset = self.text.chars().count();
        let mut marks = self.marks.clone();
        marks.extend(rest.marks.iter().map(|m| Mark {
            at: m.at + offset,
            kind: m.kind,
        }));
        Marked {
            text: format!("{}{}", self.text, rest.text),
            marks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Piece;
    use crate::kana::KanaTable;

    /// 漢字 < ひらがな < カタカナ の順に優先するスコアラー。
    struct PreferKanji;
    impl Scorer for PreferKanji {
        fn unigram(&self, s: &str) -> f64 {
            if s.chars()
                .any(|c| !matches!(c as u32, 0x3041..=0x30FF | 0x3000..=0x303F))
            {
                0.0
            } else if s.chars().any(|c| matches!(c as u32, 0x30A1..=0x30F6)) {
                2.0
            } else {
                1.0
            }
        }
        fn bigram(&self, _: Option<&str>, _: Option<&str>) -> f64 {
            0.0
        }
    }

    const FIXTURE: &str = "\
;; okuri-ari entries.
;; okuri-nasi entries.
わがはい /我輩/
ねこ /猫/
#つ /#1つ/#0つ/#2つ/
かい /貝/会/回/
";

    /// どの文も同じに採点する検証器。格子の順位だけで決まる変換を確かめる。
    struct Indifferent;
    impl crate::verify::Verifier for Indifferent {
        fn begin<'a>(&'a self, _: &str) -> Box<dyn crate::verify::VerifySession + 'a> {
            Box::new(crate::verify::Stateless(
                |sentences: &[String], queries: &[Vec<(usize, char)>]| {
                    sentences
                        .iter()
                        .zip(queries)
                        .map(|(_, queries)| crate::verify::Verdict {
                            cost: 0.0,
                            char_costs: vec![0.0; queries.len()],
                        })
                        .collect()
                },
            ))
        }
    }

    fn speculator(verifier: Box<dyn crate::verify::Verifier + Send>) -> Speculator {
        Speculator {
            verifier,
            weight: 100.0,
            rounds: 3,
            width: 2,
            stats: Default::default(),
        }
    }

    fn sekken() -> Sekken<PreferKanji> {
        Sekken {
            dict: Dictionary::parse(FIXTURE),
            user: Dictionary::default(),
            scorer: PreferKanji,
            weights: Weights::default(),
            speculator: speculator(Box::new(Indifferent)),
        }
    }

    fn roman(s: &str) -> Input {
        Input::from_roman(&KanaTable::default_table(), s)
    }

    /// 「わ」で始まる文を好む検証器。
    struct PrefersWa;
    impl crate::verify::Verifier for PrefersWa {
        fn begin<'a>(&'a self, _: &str) -> Box<dyn crate::verify::VerifySession + 'a> {
            Box::new(crate::verify::Stateless(verify))
        }
    }
    fn verify(sentences: &[String], queries: &[Vec<(usize, char)>]) -> Vec<crate::verify::Verdict> {
        sentences
            .iter()
            .zip(queries)
            .map(|(sentence, queries)| crate::verify::Verdict {
                cost: if sentence.starts_with('わ') {
                    0.0
                } else {
                    10.0
                },
                char_costs: queries
                    .iter()
                    .map(|q| if *q == (0, 'わ') { 0.0 } else { 1.0 })
                    .collect(),
            })
            .collect()
    }

    #[test]
    fn 投機的な変換で検証器が好む経路が先頭になる() {
        let mut s = sekken();
        s.speculator = speculator(Box::new(PrefersWa));
        s.speculator.width = 1;
        let r = s.henkan(&roman("WagahaiHaNekoDa"), 3);
        assert_eq!(r[0], "わがはいは猫だ");
        // 反復で得た経路の後ろは格子の順位で埋める。
        assert_eq!(r.len(), 3);
        assert!(r.contains(&"我輩は猫だ".to_string()));
    }

    #[test]
    fn 変換区間が無ければひらがなとカタカナを返す() {
        assert_eq!(sekken().henkan(&roman("neko"), 5), ["ねこ", "ネコ"]);
        // literal だけならカタカナにしても同じなので重ねない。
        assert_eq!(sekken().henkan(&roman("'emacs"), 5), ["emacs"]);
    }

    #[test]
    fn 大文字境界の文を変換する() {
        let r = sekken().henkan(&roman("WagahaihaNekodearu."), 3);
        assert_eq!(r[0], "我輩は猫である。");
    }

    #[test]
    fn セミコロン境界の文を変換する() {
        let r = sekken().henkan(&roman(";wagahai;ha;neko;dearu."), 3);
        assert_eq!(r[0], "我輩は猫である。");
    }

    #[test]
    fn 二重セミコロンをリテラルとしてかなにする() {
        assert_eq!(sekken().henkan(&roman("semi;;koron"), 1)[0], "せみ;ころん");
    }

    #[test]
    fn 読みの候補があれば格子のコストが最小の読みで変換する() {
        let input = Input::new(vec![
            Piece::kana("それは"),
            Piece::convert("ねkp").with_alternatives(["ねっこ", "ねこ"]),
        ]);
        assert_eq!(sekken().henkan(&input, 1)[0], "それは猫");
        assert_eq!(
            sekken().resolve(&input),
            Input::new(vec![Piece::kana("それは"), Piece::convert("ねこ")])
        );
    }

    /// 読みの候補ごとに入力全体の格子を組んで 1 位のコストが最小の読みを選ぶ。
    fn resolve_by_whole_lattice<S: Scorer>(s: &Sekken<S>, input: &Input) -> Input {
        let mut pieces = input.pieces.clone();
        for i in 0..pieces.len() {
            let alternatives = std::mem::take(&mut pieces[i].alternatives);
            let best = alternatives
                .into_iter()
                .filter_map(|text| {
                    pieces[i].text = text.clone();
                    let cost = s.lattice(&pieces).nbest(&s.scorer, 1).first()?.cost;
                    Some((text, cost))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            pieces[i].text = best.map_or_else(|| input.pieces[i].text.clone(), |(text, _)| text);
        }
        Input::new(pieces)
    }

    /// 表層形ごとに決まったコストを返すスコアラー。読みの選び分けが格子の前後に依るようにする。
    struct Hashed;
    impl Scorer for Hashed {
        fn unigram(&self, s: &str) -> f64 {
            s.chars().map(|c| c as u32 % 7).sum::<u32>() as f64
        }
        fn bigram(&self, l: Option<&str>, r: Option<&str>) -> f64 {
            let tail = l.and_then(|l| l.chars().last()).map_or(3, |c| c as u32);
            let head = r.and_then(|r| r.chars().next()).map_or(5, |c| c as u32);
            ((tail * 31 + head) % 11) as f64
        }
    }

    #[test]
    fn 前後に区間が続いても読みは入力全体の格子で選ぶのと同じ() {
        let s = Sekken {
            dict: Dictionary::parse(
                ";; okuri-ari entries.\nかk /書/掛/\nなk /泣/鳴/\n;; okuri-nasi entries.\n\
                 ねこ /猫/\nかい /貝/会/回/\nなか /中/仲/\nか /蚊/可/\n#つ /#1つ/#0つ/\n",
            ),
            user: Dictionary::default(),
            scorer: Hashed,
            weights: Weights::default(),
            speculator: speculator(Box::new(Indifferent)),
        };
        let alts = ["か", "かい", "かく", "なか", "ねこ", "く"];
        let texts = ["ねこ", "が", "な", "く", "かい", "で", "か", "く"];
        // 読みの候補を持つ区間を、送り仮名で前後の区間とつながる位置も含めて 1 つずつ動かす。
        for i in 0..texts.len() {
            for skip in 0..alts.len() {
                let mut pieces: Vec<Piece> = texts.iter().map(|t| Piece::convert(*t)).collect();
                pieces[i] = pieces[i]
                    .clone()
                    .with_alternatives(alts.iter().cycle().skip(skip).take(3).copied());
                let input = Input::new(pieces);
                assert_eq!(
                    s.resolve(&input),
                    resolve_by_whole_lattice(&s, &input),
                    "{i} {skip}"
                );
            }
        }
        // 読みの候補を持つ区間が複数あり、数字の literal の後ろにも来る。
        let input = Input::new(vec![
            Piece::literal("3"),
            Piece::convert("つ").with_alternatives(["つ", "か"]),
            Piece::convert("な"),
            Piece::convert("か").with_alternatives(["く", "かい", "か"]),
            Piece::convert("ねこ").with_alternatives(["ねこ", "なか"]),
        ]);
        assert_eq!(s.resolve(&input), resolve_by_whole_lattice(&s, &input));
    }

    #[test]
    fn 先頭のかな区間はかなとして先頭に付く() {
        let r = sekken().henkan(&roman("soreHaNekoDa"), 1);
        assert_eq!(r[0], "それは猫だ");
    }

    #[test]
    fn 辞書を引く区間が_1_つだけの語は上位の後ろに同音語をすべて続ける() {
        let input = Input::new(vec![Piece::convert("かい")]);
        let r = sekken().henkan(&input, 1);
        assert_eq!(r.len(), 3, "{r:?}");
        for s in ["貝", "会", "回"] {
            assert!(r.contains(&s.to_string()), "{r:?}");
        }
        // 区間が 2 つ以上なら上位だけ。
        let input = Input::new(vec![Piece::convert("ねこ"), Piece::convert("かい")]);
        assert_eq!(sekken().henkan(&input, 1).len(), 1);
    }

    #[test]
    fn 文頭の数字の_literal_も数値変換で書き換えられる() {
        let input = Input::new(vec![Piece::literal("3"), Piece::convert("つ")]);
        let r = sekken().henkan(&input, 5);
        assert!(r.contains(&"3つ".to_string()), "{r:?}");
        assert!(r.contains(&"三つ".to_string()), "{r:?}");
    }

    #[test]
    fn そのまま出す区間は変換せず文に入る() {
        let input = Input::new(vec![
            Piece::literal("Emacs"),
            Piece::convert("で"),
            Piece::convert("ねこ"),
            Piece::literal("Vim"),
            Piece::convert("だ"),
        ]);
        assert_eq!(sekken().henkan(&input, 1)[0], "Emacsで猫Vimだ");
    }

    #[test]
    fn そのまま出す区間は投機の位置合わせを経ても崩れない() {
        let mut s = sekken();
        s.speculator = speculator(Box::new(PrefersWa));
        let input = Input::new(vec![
            Piece::literal("Emacs"),
            Piece::convert("で"),
            Piece::convert("わがはい"),
            Piece::literal("Vim"),
            Piece::convert("だ"),
        ]);
        // 文頭の英字は格子の外の head になり、検証器の問い合わせ位置はその分ずれる。
        let r = s.henkan(&input, 3);
        assert_eq!(r[0], "Emacsで我輩Vimだ", "{r:?}");
        assert_eq!(r.len(), 3);
        // どの候補も英字の区間はそのまま、間の変換区間だけが変わる。
        assert!(
            r.iter()
                .all(|c| c.starts_with("Emacs") && c.contains("Vim")),
            "{r:?}"
        );
    }

    #[test]
    fn 途中のかな区間は辞書を引かずかなのまま入る() {
        let input = Input::new(vec![
            Piece::convert("ねこ"),
            Piece::kana("わがはい"),
            Piece::convert("だ"),
        ]);
        assert_eq!(sekken().henkan(&input, 1)[0], "猫わがはいだ");
    }

    #[test]
    fn 文頭の_abbrev_区間と山括弧の印を通して辞書を引く() {
        let mut s = sekken();
        s.dict =
            Dictionary::parse(";; okuri-nasi entries.\nemacs /Ｅｍａｃｓ/\nお> /御/\n>かい /会/\n");
        assert_eq!(s.henkan(&roman("/emacs"), 1)[0], "Ｅｍａｃｓ");
        assert_eq!(s.henkan(&roman("O>Kai"), 1)[0], "御会");
    }

    #[test]
    fn 空の入力は空の候補を返す() {
        assert_eq!(sekken().henkan(&Input::default(), 3), [""]);
    }

    fn marks(pairs: &[(usize, Kind)]) -> Vec<Mark> {
        pairs.iter().map(|&(at, kind)| Mark { at, kind }).collect()
    }

    #[test]
    fn 候補に各区間の頭の文字位置と種類を付ける() {
        let r = sekken().henkan_marked(&roman("soreHaNekoDa"), 1);
        assert_eq!(r[0].text, "それは猫だ");
        assert_eq!(
            r[0].marks,
            marks(&[(2, Kind::Convert), (3, Kind::Convert), (4, Kind::Convert)])
        );
        // 位置は byte でなく文字で数える。綴りのままの区間も同じ。
        let input = Input::new(vec![
            Piece::literal("Emacs"),
            Piece::convert("で"),
            Piece::convert("ねこ"),
            Piece::literal("Vim"),
            Piece::convert("だ"),
        ]);
        assert_eq!(
            sekken().henkan_marked(&input, 1)[0].marks,
            marks(&[
                (0, Kind::Literal),
                (5, Kind::Convert),
                (6, Kind::Convert),
                (7, Kind::Literal),
                (10, Kind::Convert)
            ])
        );
    }

    #[test]
    fn 二つの区間をまとめた候補は頭の区間の種類で印を_1_つにする() {
        let input = Input::new(vec![Piece::literal("3"), Piece::convert("つ")]);
        let r = sekken().henkan_marked(&input, 5);
        let three = r.iter().find(|m| m.text == "三つ").expect("三つ");
        assert_eq!(three.marks, marks(&[(0, Kind::Literal)]));
        let digit = r.iter().find(|m| m.text == "3つ").expect("3つ");
        assert_eq!(
            digit.marks,
            marks(&[(0, Kind::Literal), (1, Kind::Convert)])
        );
    }

    #[test]
    fn 同音語とかなだけの候補にも区間の頭の印を付ける() {
        let input = Input::new(vec![Piece::kana("それは"), Piece::convert("かい")]);
        for m in sekken().henkan_marked(&input, 1) {
            assert_eq!(m.marks, marks(&[(3, Kind::Convert)]), "{m:?}");
        }
        let r = sekken().henkan_marked(&roman("kyou'emacs"), 5);
        for m in &r {
            assert_eq!(m.marks, marks(&[(3, Kind::Literal)]), "{m:?}");
        }
    }

    #[test]
    fn 印付きの候補の文字列は_henkan_と同じ() {
        let input = roman("WagahaihaNekodearu.");
        let texts: Vec<String> = sekken()
            .henkan_marked(&input, 3)
            .into_iter()
            .map(|m| m.text)
            .collect();
        assert_eq!(texts, sekken().henkan(&input, 3));
    }
}
