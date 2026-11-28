# sekken

SKK 風の一括変換による Emacs 用日本語入力。

漢字とかなの境界を大文字で示した roman 列（例: `WagahaihaNekodearu.`）を
そのまま打つと、打鍵に合わせて「吾輩は猫である。」が overlay に見え、
語の終わり（空白や改行）で確定の打鍵なしにそのまま置き換わる。
かな・カナなどの内部モードや未確定状態を持たない。

大文字の代わりに `;` でも境界を示せる。`;wagahai;ha;neko;dearu.` は
同じ文になり、リテラルの `;` は `;;` と打つ。英単語は `'` で開いて
綴りのまま出す（`Kyouha'Emacs;wo;tsukau` → 今日はEmacsを使う）。
`/` は abbrev の入口なので、和文の中の `/` は `//` と打つ。

- `sekken-rs/` — 変換エンジン（Rust）。コマンドラインでの変換と、Emacs から使う JSON-RPC サーバー
- `lisp/` — Emacs 側（`sekken-mode`）
- `share/kana-table.tsv` — ローマ字かな変換表。Emacs Lisp とコマンドラインの両方が読む（実体は `sekken-rs/core/kana-table.tsv`）
  - 1 行が `ローマ字<TAB>かな`。省略できる 3 列目は、キーの末尾のうち次のキーの先頭として読み直す文字（`kk<TAB>っ<TAB>k` で `kka` → っか）
  - 4 列目が `end` の行は、区間を終えるときだけ使う。どのキーにも当たらず区間の末尾に残った綴りを、確定や変換のときにそのかなにする（`n<TAB>ん<TAB><TAB>end`）

ローマ字からかなへの変換はエディタ側が行い、エンジンにはかなと変換境界を送る。
入力中のかな表示をエンジンに頼らず出すために、どのエディタもこの変換を持つので、
エンジンは綴りを受け取らない（「エンジンの入力」）。

## 入力の規約

- 大文字で始まる部分が 1 セグメント。セグメントの読みは SKK 辞書で前方一致に引き、残りはかなとして続ける
  - `Nekoha` → 猫は、`Kakimasu` → 書きます
- 送り仮名は SKK と同じく次のセグメントでも表せる（`KaKu` → 書く）
- 大文字を含まなければ、ひらがな（とカタカナ）になる
- 子音を重ねると促音になる（`kk` → っk、`kka` → っか）。子音 1 文字は母音が来るまで綴りのまま見える
- `ん` は `nn` か、`n` の後に `n` `y` 以外の子音を打つと出る（`kanji` → かんじ）。`n` 1 文字は次を打つまで綴りのまま見え、そのまま確定や変換をすれば `ん` になる
- 記号は `.` → 。、`,` → 、、`z/` → ・ のように変換表に従う。`z` の後の空白は全角空白になり、語を終えない
- `/` で始めた部分は SKK の abbrev。かなにせず、打った綴りをそのまま見出しにして引く（`/emacs` → Emacs、`/GPL` → GNU General Public License）
  - 次の `;` まで続き、中の `/` `'` と大文字は綴りの一部（`/a/b` の見出しは a/b）
- `'` で始めた部分は綴りのまま出す（`Kyouha'Emacs;wo;tsukau` → 今日はEmacsを使う）。abbrev と違い辞書を引かないので、`'rust` は ラスト にならず rust のまま
  - 次の `;` まで続き、中の `/` `'` と大文字は綴りの一部（`'don't` → don't、`'https://example.com;wo` → https://example.comを）
- 二重の `;` はどの部分でも、二重の `/` `'` はかなの部分でだけ、その文字 1 つになる（`'a;;b` → a;b、`ka''na` → か'な）
  - 中の空白も語を終えない（`Kyouha'git branch;wo;tsukau` → 今日はgit branchを使う）。英語を数語挟んでも文は 1 語のまま
- `>` は SKK の接頭辞・接尾辞の境界。前の部分は `お>` の見出しでも、後の部分は `>かい` の見出しでも引く（`O>Kai` → 御会、`Toukyou>Kai` → 東京会）
  - どちらに付くかは打鍵からは決まらないので、エンジンが両方を候補にして文全体の採点で選ぶ
- `;` `/` `'` `>` の直後の大文字や `;` は新しいセグメントを作らず、その部分を続ける（`;Kai` は `;kai`、`;o>;kai` は `O>Kai` と同じ）。直後の `/` はその部分を abbrev に、`'` は綴りのままにする

## エンジンの入力

`sekken server` は標準入出力で JSON-RPC 2.0（LSP と同じ `Content-Length` 区切り）を話す。
`henkan` の params は、エディタがかなにして種類を付けた区間の列。

```json
{"pieces": [{"kind": "convert", "text": "きょう"},
            {"kind": "convert", "text": "は"},
            {"kind": "literal", "text": "Emacs"},
            {"kind": "abbrev", "text": "GPL"},
            {"kind": "convert", "text": "お", "prefix": true},
            {"kind": "convert", "text": "かい", "suffix": true}],
 "top": 10}
```

| kind | 扱い |
|---|---|
| `kana` | 辞書を引かず、かなのまま出す（先頭の小文字など） |
| `convert` | 読みとして SKK 辞書を引く（大文字または `;` で始めた部分） |
| `literal` | 変換せずそのまま出す（`'` で始めた部分） |
| `abbrev` | 綴りをそのまま SKK の abbrev の見出しとして引く（`/` で始めた部分） |

`convert` の区間には `>` の印を付けられる。`prefix` が真なら直後に `>` があり
`お>` のような接頭辞の見出しでも引く。`suffix` が真なら直前に `>` があり
`>かい` のような接尾辞の見出しでも引く。省略すれば偽。

区間には `alternatives`（文字列の配列）で `text` の代わりに読める候補を付けられる。
エンジンは候補のうち格子のコストが最小のものに置き換えてから変換し、`adapt` も同じ
読みで学ぶ。エディタは打ち間違いで読めない英字が残った区間（`Kanjhi` の かんjひ）に、
直した読み（かんじ、かんひ など）を付けて送る。

区間の種類はエディタが決め、エンジンは文字から推測しない。エディタは末尾の子音も
母音を待たずに表のとおり送る（`Kak` は かk、`Kakk` は かっk、`Kaki` で かき に変わる）。
応答は `{"candidates": ["今日はEmacs", ...], "marks": [[[0, "convert"], [2, "convert"], [3, "literal"]], ...]}`。
`marks` は `candidates` と同じ順で、候補の中で各区間が始まる位置（先頭からの文字数）と
その区間の種類を並べる。送り仮名や数値変換で 2 区間を 1 語にした候補は、頭の区間の印だけを持つ。
他に `version`、`register`、`shutdown`、通知 `exit` がある。

`register` の params は `{"yomi": "わらし", "surface": "藁市"}`。送りなしの語として
`--user-jisyo` のユーザー辞書に足し、そのファイルに書く。`--user-jisyo` が無い、語に `/` や `;` を
含む、ファイルに書けない、のどれもエラーで断り、エンジンは動き続ける。

## 準備

エンジンは nix で組む。`./result/bin/sekken` ができる。

```sh
nix build
```

エンジンは 4 つのファイルを必要とする。

| もの | 入手 |
|---|---|
| vibrato 辞書 `system.dic.zst` | https://github.com/daac-tools/vibrato/releases/download/v0.5.0/ipadic-mecab-2_7_0.tar.xz を展開する |
| SKK 辞書 `SKK-JISYO.L` | https://raw.githubusercontent.com/skk-dev/dict/master/SKK-JISYO.L |
| n-gram モデル `model.zst` | https://github.com/Warashi/sekken/releases |
| 文字言語モデル `lm.zst` | https://github.com/Warashi/sekken/releases |

`model.zst` は Wikipedia 日本語版と FineWeb-2 日本語の文から数えた語の bigram で、
格子を作るのに使う。`lm.zst` は文字言語モデルで、その提案で格子を再探索して
候補を決める。どちらも必須で、エンジンと同じ版の Release のものを使う。
形式が変わると古い組み合わせは読めない。
Release はモデルを配るためだけに作り、版はモデルを作り直したときだけ上げる。
学習済みモデルは CC BY-SA 4.0 で、出典と条件は Release に添付した `THIRD-PARTY.md` にある。

### 手元で変換を試す

```sh
./result/bin/sekken henkan --dic system.dic.zst --model model.zst --jisyo SKK-JISYO.L \
  --lm lm.zst WagahaihaNekodearu.
```

ユーザー辞書があれば `--user-jisyo user-jisyo` も渡す。形式は UTF-8 の SKK-JISYO と同じで、
送りなしの見出しだけを読む。

`lm.zst` の線形層は int8 の行列積で読む（重みは行ごと、入力は行ごとに量子化し、
漸化式と正規化は f32 のまま）。int8 の内積命令を実行時に確かめて使う:
aarch64 の dot product（`asimddp`。Apple Silicon、Neoverse N1 など）、x86_64 の AVX-512 VNNI
（Intel Ice Lake 以降、AMD Zen 4 以降など）か AVX-VNNI（Intel Alder Lake 以降など）。どれも無い
CPU か `--lm-f32` を付けたときは f32 のまま読む（使った命令は起動時に stderr に出る）。
自分の文 642 文と Wikipedia で、先頭一致は f32 と変わらない。AVX-512 VNNI の x86 では
打鍵 1 回の変換が約 1.5 倍速くなった。

## Emacs での設定

```elisp
(require 'sekken)
(setopt sekken-server-program "/path/to/sekken"
        sekken-server-dic "~/.config/sekken/system.dic.zst"
        sekken-server-model "~/.config/sekken/model.zst"
        sekken-server-jisyo "~/.config/sekken/SKK-JISYO.L"
        sekken-server-lm "~/.config/sekken/lm.zst"
        default-input-method "japanese-sekken")
```

設定はエンジンの起動時に読むので、`require` との順序は問わない。

`C-\` で sekken を有効・無効にする。有効なバッファでは mode-line 左端に
`-かな:-` が出て、入力中の語が overlay に表示される。入力中の語は、自分が打ち始めた
位置からポイントまでの文字で、もとからバッファにある文字や貼り付けた文字は語に
ならない（`C-j` でも変換できない）。辞書を引く部分のある語は
打鍵に合わせて 1 位候補が見える。打ち足した語の候補が届くまでは、それまでの
1 位候補に打ち足した分のかなを繋いだものが見え、かなには戻らない。辞書を引く
部分の無い語はかなが見える。かなでも候補でも、各部分の頭に種類の印（`▽`、abbrev は
`▽/`、literal は `▽'`）が付く（`KyouHa/emacs` → ▽今日▽は▽/Emacs）。印を付ける種類は
`sekken-mark-kinds`（既定は `(convert literal abbrev)`、nil なら付けない）、範囲は
`sekken-mark-scope`（`all` で全部分、`last` で最後の部分だけ）で選ぶ。

確定の打鍵は無い。語を続けるコマンド（文字の挿入、後退削除、`C-j`、undo）以外の
コマンドは、走る前に見えていたものにそのまま置き換える。置き換えは見えていたものを
そのまま入れるだけで、新しい変換は待たない。候補がまだ届いていなければ、見えていた
かな（打ち足す前の 1 位候補に残りのかなを繋いだもの、または全部かな）のまま
置き換わる。保存や送信の直前にエンジンの応答を待って止まるより、見えていたものが
そのまま入る方を選んでいる。最新の候補が要るときは `C-j` を使う。境界の `▽` は
overlay に見せるだけで、バッファには入らない。空白や改行を打つ、移動する、
送信する、保存する、バッファを切り替える、のどれでも置き換わり、打ったキー本来の
動作は妨げない。語を伸ばす・縮める打鍵では置き換わらない。空白と改行以外の打てる
文字はすべて語の文字なので（`1on1` のような数字混じりの語も 1 語として打てる）、
日本語の文は空白か改行まで 1 語として扱われ、改行で一括して置き換わる。
`'` の綴りの中では空白も語の文字なので、`'git branch` のように英語を数語挟んでも
そこでは置き換わらない。`z` の後の空白も全角空白のキーとして語に含める。
DEL と backspace は入力中の語の末尾をかな 1 つ分消す（`Nekoga` → `Neko`、
`nekko` → `nek`）。綴りのままの区間は 1 文字、1 文字に見える二重の `;;` などは
2 文字を消す。語が無いときとリージョンがあるときは、major mode などがそのキーに
割り当てたコマンド（org-mode の `org-delete-backward-char` など）が動く。
別のキーの後退削除は `sekken-live-continue-commands` に足す。足さないと、そのキーを
押した時点で語が置き換わってから削除が走る。

1 位以外の候補を選ぶには `C-j`（`sekken-mode-map` の `sekken-convert`。別のキーにするなら
`keymap-set sekken-mode-map` で付け替える）を使う。候補が `completion-in-region` に渡るので、`completion-in-region-function`
の UI（corfu など）に出る。Emacs 標準の UI では `*Completions*` に出て、`M-<down>`・`M-<up>` で動き `M-RET` で選ぶ。
corfu は既定ではミニバッファで有効にならないので、検索などのミニバッファでも corfu で選ぶなら `global-corfu-minibuffer` を設定する。
一覧が出ている間は、一覧を動く・絞る・閉じるキーで
語は置き換わらない。候補を選んでそのまま次の語を打ち始められる。ポイント直前に変換する入力が無ければ、そのキーの元の
コマンド（改行など）が動く。

isearch（`C-s` など）の中で打つと、sekken が有効なミニバッファで読む。RET で見えていた
ものが検索文字列に足され、検索が続く。`C-g` はそのミニバッファの入力だけを取り消す。

候補は文全体の上位 `sekken-convert-max-candidates`（既定 10）個で、文の中の 1 語の同音語が多い（こうしょう は
辞書に 28 個）と後ろの語は一覧に出ない。辞書を引く区間が 1 つだけの語（`Koushou`、`Koushouwo`）は、上位の後ろに
その読みの同音語をすべて続ける。文の中の 1 語が外れたら、確定してからその語だけを打ち直して選ぶ。打ち直した語の
前後に和文が続いていれば、その語を含む文（手前の「。」か空行の後から、後ろの「。」まで）を本人の n-gram に
数え直す（下の個人化）。

- 辞書を引く部分の無い語（小文字だけ、または `'` の綴りだけ）は、語の終わりでひらがなと綴りに置き換わる（`C-j` でもその場で置き換わる）
- 境界で終わる語（`Neko;`、`'git branch;`）は、末尾の境界を打たなかったものとして手前までが置き換わる（猫、git branch）。境界で終わる語は先読みしないので、置き換わるのは境界の手前までで見えていたものになる。`C-j` なら `O>` を `お>` の見出しで引く。境界だけの語（`;`）は置き換わらず残る
- 置き換わった結果が英字で終わっても（`kyouha'Emacs` → `きょうはEmacs`）、その英字は次の語に含まれない。置き換わった文字を削除しても語には戻らず、続けて打った文字が新しい語になる
- 置き換えを undo で取り消してローマ字に戻せば、その語は入力中に戻り、続きを打つか語の終わりでまた置き換わる。Emacs は打鍵を 20 文字ずつまとめて undo するので、長い語は先頭部分だけ戻り、短い語は 1 回の undo で消える。redo で綴りが戻ったときはカーソルを綴りの末尾へ動かして語に戻す（Emacs の redo はカーソルを挿入位置の先頭に置くため）

エンジンは最初の変換時にサブプロセスとして起動し、Emacs 終了時に止まる。
落ちた場合は次の変換で再起動し、連続して落ちたら `M-x sekken-server-restart` を待つ。
打鍵ごとの先読みが失敗しても打鍵は止まらず（候補が来ないまま語が終われば、
見えていたかなで置き換わる）、最後の失敗の理由は `sekken-convert-last-error` に残る。

### ユーザー辞書

SKK 辞書に無い固有名詞や自分の語彙は `M-x sekken-register` で足す。置き換わった語を
バッファで直し、直した語を region で選んで呼ぶと、読みは最後に置き換えた語のかなが
既定値になる。sekken で打ち直した場合は直した語の読みが既定値になるので、外れた語の
読みは `M-p` の履歴で戻す。region が無ければ語も聞く。読みはローマ字で打ってもかなになり、
大文字や `;` の境界は読みに残らない。登録できるのは送りなしの語だけで、`/` と `;` を
含む語は辞書の形式を壊すので断る。

登録した語はエンジンがユーザー辞書（`sekken-server-user-jisyo`。既定は
`user-emacs-directory` の `sekken-jisyo`）に書き、次の変換から SKK 辞書より先に引く。
登録は、その読みを登録した語に確定した 1 回分として個人化（次の節）にも学習させる。
辞書に足すだけでは、SKK 辞書に同じ読みの語があると助詞付きで打ったときに登録した語が
先に出ないことがあり、外れた語で置き換わった文を個人化が学習した後は単独でも先に出ない。
学習の 1 回分を足すと、単独で打てば外れた語を何度学習した後でも次の変換から登録した語が
先に出る。助詞付きは外れた語の学習が 1 回程度までなら先に出るが、何度も学習した後や
文の中では外れた語が勝つことが残る。その場合は登録した語を `C-j` で一度選べば次から
先に出る。

### 個人化

エンジンの候補で語が確定するたび（語の終わりで 1 位候補に置き換わったとき、
`C-j` で候補を選んだとき）と `M-x sekken-register` で語を登録したとき、
その読みと文をエンジンに送り、`lm.zst` の出力層
（最後の線形層の重みと bias）を 1 歩動かす。動かすのは出力層だけで、他の層と
`model.zst`、辞書は変わらない。誤変換かどうかは見ないので、確定した文はそのまま
学習に回る。候補が届く前にかなのまま置き換わった語と、辞書を引かない語は
エンジンの変換ではないので送らない。歩幅は `--adapt-lr`（既定 3e-3）で決める。
学習は変換とは別のスレッドで走り、変換の応答は待たせない。
動かすたびに、元の `lm.zst` の出力層との差の一部（`--adapt-lr` × `--adapt-anchor`、既定 10 なら 3%）を
戻す。戻さないと出力層は確定を重ねるほど元から離れ続け、本人の文を数千文確定すると一般の文の変換が崩れる
（sekken-train の experiments/2026-10-13-adapt-anchor: 4,763 文で Wikipedia の先頭一致が 37.7% から 19.1%。
引き戻すと 37.5% に留まり、自分の文の伸びはほぼ変わらない）。

動いた出力層は、エンジンをきちんと止めたとき（Emacs の終了、
`M-x sekken-server-restart`）に `sekken-server-adapted-lm`（既定は
`user-emacs-directory` の `sekken-lm.zst`）に書く。書くのは出力層と、元にした `lm.zst` の指紋だけで、
`lm.zst` は書き換えない（配布物が読み取り専用の場所にあっても困らないようにするため）。次の起動は
`sekken-server-lm` を読んでから、指紋が合えば出力層をこのファイルの値に差し替える。
エンジンが落ちた場合はその起動の間に学習した分が消える。

`lm.zst` を新しいものに入れ替えると指紋が合わなくなり、古いモデルから作った出力層は読まずに新しい `lm.zst` から
学習し直す（次の保存で上書きされる）。確定した文は保存しないので、新しいモデルに学習し直す元は無い。本人の n-gram
（`--personal`）は語の回数だけなので、`lm.zst` を入れ替えてもそのまま使える。学習した分を捨てるには、このファイルを
消す。このファイルが読めなければ、理由を stderr に出して `lm.zst` で起動する。`sekken-server-adapted-lm` を
nil にすれば個人化しない。

同じ確定した文で、本人の語の n-gram も数える（`--personal`）。自分の文の外れは
格子／講師、投機／登記、効く／聞く のように技術文の語彙で同じ語が繰り返し外れる
ものが多く、配布の `model.zst` はそれを知らないので、確定した文の語をそのまま
数えて `model.zst` の bigram に混ぜる。文脈なしの段は `model.zst` の bigram を
文脈ごと残し、本人と `model.zst` の語の出現率の比を掛ける（本人の文によく出る語を
上げても、`model.zst` が文脈で決めている語は押しのけない）。その上に本人の
bigram・trigram を Witten-Bell の補間で重ねる。格子の接続では 2 語まで、それより
長い文脈（既定 3 語、`--personal-order`）は投機で採点する文全体に足す。
何も数えていなければ `model.zst` のままなので、数え始める前の変換は変わらない。
数えるのは 1 文 0.1 ms もかからず、変換と同じスレッドでやる。
`C-j` で選んだ語の前後に和文が続いていれば（確定した文の 1 語を打ち直したとき）、その語を含む文も数え直す。
打ち直した語だけでは前後の語とのつながりが入らず、最初に確定した外れた文のつながりの方が強く残るため。
数えた回数は減らせないので、外れた文は数えたまま残る。

数えた分はエンジンをきちんと止めたときに `sekken-server-personal`（既定は
`user-emacs-directory` の `sekken-personal.zst`）に書き、次の起動で読む。
語は表層形のハッシュで持つので、ファイルから確定した文は復元できない。大きさは
確定した文の量で増え、100 万字ほど数えて 9 MB になる。捨てるにはこのファイルを
消す。`model.zst` を入れ替えても消さなくてよい（語を表層形で持ち、`model.zst` の
語彙に依らないため）。`sekken-server-personal` を nil にすれば数えない。

本人の n-gram は確定した文から数えるので、使い始めは空で効かない。これまでに書いた org・Markdown の文は
`M-x sekken-learn-files` で先に数えておける。ファイルかディレクトリを聞き、ディレクトリなら中の `.org`
と `.md`（`sekken-learn-extensions`）を再帰的に読む（名前が `.` で始まるディレクトリは飛ばす）。段落
（空行・見出し・表・ドロワー・箇条書きの頭で区切る）の折り返しをつなぎ直して「。」で切り、和文の字を含む
文をエンジンに送る。エンジンは数えてすぐ `sekken-server-personal` に書く。同じ文を何度数えても回数は
足されるので、同じファイルを 2 度数えない。自分のメモ約 4,800 文を数えると、英数字を含む自分の文の先頭一致が
73.9% から 80.1% に上がり、代わりに Wikipedia の文が 2.1 ポイント下がった
（sekken-train の experiments/2026-10-13-personal-seed）。Emacs を使わずに数えるなら
`sekken learn --dic system.dic.zst --personal sekken-personal.zst < sentences.txt`（1 行 1 文）。
エンジンは終了時に本人の n-gram を書くので、このコマンドはエンジンを止めてから使う。

## ライセンス

| もの | ライセンス |
|---|---|
| コード（`sekken-rs/`、`lisp/`） | MIT（`LICENSE`） |
| ローマ字かな変換表（`share/kana-table.tsv`） | zlib。skkeleton の変換表を TSV にしたもの |
| 学習済みモデル（model.zst、lm.zst） | CC BY-SA 4.0。Wikipedia 日本語版の本文、FineWeb-2 日本語、zenz-v2.5-dataset から作った派生物 |
| vibrato 辞書（IPA 辞書） | NAIST の独自許諾。再配布には `COPYING` の再掲が要る |
| SKK 辞書（SKK-JISYO.L） | GPL-2.0 以降。実行時にデータとして読むだけで、コードにもモデルにも含まれない |

出典と各許諾の本文は `THIRD-PARTY.md` にまとめている。

## 開発

```sh
nix develop
cd sekken-rs && cargo test && cargo clippy --all-targets
cd lisp && ./test/run.sh
nix flake check
```

Emacs 側の入力性能は、長さと literal 内の空白の有無を変えて計測できる。
長い入力の末尾で 1 文字の挿入・後退削除・カーソル移動を行い、コマンド前後の
hook を含む同期処理の平均・最大時間と GC の回数・時間を出す。
各条件を同じ入力から 5 回ずつ測り、入力と候補キャッシュの準備は時間に含めない。
候補はダミーで、エンジンの応答待ちを再現するため、モデルは不要。
実際の描画やエンジンの応答時間は測らない。

```sh
emacs -Q --batch -L lisp -l lisp/test/sekken-benchmark.el -f sekken-benchmark-run
```

`.elc` の有無と GC 設定で値が変わるので、比較時は同じ条件に揃える。
回数や長さを変えるときは、`-f sekken-benchmark-run` の代わりに
`--eval '(sekken-benchmark-run 20 (quote (100 400 1000)))'` を渡す。

実際のエンジンを起動して Emacs から通しで確かめるには、5 つのパスを環境変数で渡す。

```sh
SEKKEN_BIN=./result/bin/sekken SEKKEN_DIC=... SEKKEN_MODEL=... SEKKEN_JISYO=... SEKKEN_LM=... \
  emacs -Q --batch -L lisp -l lisp/test/e2e.el
```

モデルの学習と評価は別リポジトリ（sekken-train）で行う。
