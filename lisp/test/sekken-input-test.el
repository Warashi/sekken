;;; sekken-input-test.el --- sekken-input のテスト -*- lexical-binding: t -*-

;; SPDX-License-Identifier: MIT
;;; Code:

(require 'ert)
(require 'sekken-input)
(require 'sekken-test)

;; 解析結果の 1 つだけを見る入口。本体は `sekken-input-analyze' を使うので、
;; テストの期待値を短く書くためにここで定義する。

(defun sekken-input-display (roman)
  "ROMAN の表示文字列。"
  (plist-get (sekken-input-analyze roman) :display))

(defun sekken-input-ready-p (roman)
  "ROMAN を先読みしてよいか。"
  (plist-get (sekken-input-analyze roman) :ready))

(defun sekken-input-converts-p (roman)
  "ROMAN に辞書を引く区間があるか。"
  (plist-get (sekken-input-analyze roman) :converts))

(defun sekken-input-commit (roman)
  "ROMAN を候補を使わずに置き換える文字列。"
  (plist-get (sekken-input-analyze roman) :commit))

(defun sekken-input-has-boundary-p (roman)
  "ROMAN が変換境界を含むか。"
  (and (cdr (sekken-input-segment roman)) t))

(ert-deftest sekken-input/途中で止めて再開しても一括の分割と一致する ()
  (dolist (roman '("kyouHa'git branch;wo;Tsukau"
                   "'don''t stop;;now//here;O>;Kai/GPL;z "
                   "semi;;;koron/z;;Ha" "z/'';;//Neko" ""))
    (let ((reader (sekken-input-reader-create)))
      (dotimes (end (1+ (length roman)))
        (sekken-input-read-until reader roman end)
        (should
         (equal
          (cons (sekken-input-reader-head reader)
                (append (reverse (sekken-input-reader-segments reader))
                        (when (sekken-input-reader-current reader)
                          (list (sekken-input-reader-current reader)))))
          (sekken-input-segment
           (substring roman 0 (sekken-input-reader-index reader)))))))))

(ert-deftest sekken-input/1_度の解析から表示と先読みと送信を導く ()
  ;; 境界で終わる語は、表示に ▽ を残したまま、閉じた区間だけを送る。
  (let ((analysis (sekken-input-analyze "Neko;")))
    (should (equal (plist-get analysis :display) "▽ねこ▽"))
    (should (equal (plist-get analysis :pieces) [(:kind "convert" :text "ねこ")]))
    (should (plist-get analysis :converts))
    (should-not (plist-get analysis :ready)))
  (let ((analysis (sekken-input-analyze "kyouha'Emacs")))
    (should (plist-get analysis :ready))
    (should-not (plist-get analysis :converts))
    (should (equal (plist-get analysis :commit) "きょうはEmacs"))))

(ert-deftest sekken-input/表示は区間の頭の位置と種類を持つかなから作る ()
  (should (equal (plist-get (sekken-input-analyze "kyouHa/emacs") :marked)
                 '("きょうはemacs" (0 . kana) (3 . convert) (4 . abbrev))))
  (should (equal (plist-get (sekken-input-analyze "O>Kai") :marked)
                 '("お>かい" (0 . convert) (2 . convert))))
  (should (equal (plist-get (sekken-input-analyze "") :marked) '(""))))

(ert-deftest sekken-input/表示の印は設定で選ぶ ()
  (let ((sekken-mark-scope 'last))
    (should (equal (sekken-input-display "NekoGa") "ねこ▽が"))
    (should (equal (sekken-input-display "Neko;") "ねこ▽")))
  (let ((sekken-mark-kinds '(literal)))
    (should (equal (sekken-input-display "Kyou'emacs") "きょう▽'emacs"))))

(ert-deftest sekken-input/閉じただけの末尾の区間の種類を返す ()
  ;; 送る区間には無いので、候補に印を差すときはエディタが足す。
  (should (eq (plist-get (sekken-input-analyze "Neko;") :tail) 'convert))
  (should (eq (plist-get (sekken-input-analyze "O>") :tail) 'convert))
  (should (eq (plist-get (sekken-input-analyze "neko'") :tail) 'literal))
  (should (eq (plist-get (sekken-input-analyze "Neko/") :tail) 'abbrev))
  (should-not (plist-get (sekken-input-analyze "Neko") :tail))
  (should-not (plist-get (sekken-input-analyze "'emacs'") :tail)))

(ert-deftest sekken-input/確定の文字列は表示から境界の印だけを落とす ()
  (pcase-dolist (`(,roman ,display ,commit)
                 '(("Neko" "▽ねこ" "ねこ")
                   ("NekoGa" "▽ねこ▽が" "ねこが")
                   ("kyouHa" "きょう▽は" "きょうは")
                   ("Neko;" "▽ねこ▽" "ねこ")
                   ("/emacs" "▽/emacs" "emacs")
                   ("'Emacs" "▽'Emacs" "Emacs")
                   ("O>" "▽お>▽" "お")
                   ;; 末尾の子音も母音を待たずに変換する。
                   ("Nek" "▽ねk" "ねk")
                   ("Nek;" "▽ねk▽" "ねk")))
    (let ((analysis (sekken-input-analyze roman)))
      (should (equal (plist-get analysis :display) display))
      (should (equal (plist-get analysis :commit) commit)))))

(ert-deftest sekken-input/大文字境界を▽で示してかなにする ()
  (should (equal (sekken-input-display "WagahaihaNek") "▽わがはいは▽ねk"))
  (should (equal (sekken-input-display "kyouHa") "きょう▽は"))
  (should (equal (sekken-input-display "neko") "ねこ"))
  (should (equal (sekken-input-display ";shokai;kougi") "▽しょかい▽こうぎ"))
  (should (equal (sekken-input-display "semi;;koron") "せみ;ころn")))

(ert-deftest sekken-input/エンジンに送る種類付きのかな区間にする ()
  (should (equal (sekken-input-pieces "soreHaNekoDa")
                 [(:kind "kana" :text "それ")
                  (:kind "convert" :text "は")
                  (:kind "convert" :text "ねこ")
                  (:kind "convert" :text "だ")]))
  (should (equal (sekken-input-pieces ";shokai;kougi")
                 [(:kind "convert" :text "しょかい")
                  (:kind "convert" :text "こうぎ")]))
  (should (equal (sekken-input-pieces "neko") [(:kind "kana" :text "ねこ")]))
  (should (equal (sekken-input-pieces "") [])))

(ert-deftest sekken-input/読めない英字の残った変換区間に直した読みの候補を付けて送る ()
  (let ((piece (aref (sekken-input-pieces "SoreHaKnaji") 2)))
    (should (equal (plist-get piece :text) "kなじ"))
    (should (seq-contains-p (plist-get piece :alternatives) "かんじ")))
  (should (equal (sekken-input-pieces "Kanji") [(:kind "convert" :text "かんじ")]))
  ;; エンジンが採点しないかなの区間と、綴りのままの区間には付けない。
  (should (equal (sekken-input-pieces "knaji") [(:kind "kana" :text "kなじ")]))
  (should (equal (sekken-input-pieces "'knaji") [(:kind "literal" :text "knaji")])))

(ert-deftest sekken-input/末尾の子音も表のとおり変換して送る ()
  ;; `k' は表に無いので綴りのまま、`kk' で っk、`ka' が来れば か に変わる。
  ;; `z' + 子音のキーも同じ規則で通る。
  (should (equal (sekken-input-pieces "KaK")
                 [(:kind "convert" :text "か") (:kind "convert" :text "k")]))
  (should (equal (sekken-input-pieces "Kak") [(:kind "convert" :text "かk")]))
  (should (equal (sekken-input-pieces "Kakk") [(:kind "convert" :text "かっk")]))
  (should (equal (sekken-input-pieces "nek") [(:kind "kana" :text "ねk")]))
  (should (equal (sekken-input-pieces "neka") [(:kind "kana" :text "ねか")]))
  (should (equal (sekken-input-pieces "Kan") [(:kind "convert" :text "かん")]))
  (should (equal (sekken-input-pieces "nekozh") [(:kind "kana" :text "ねこ←")])))

(ert-deftest sekken-input/区間ごとに区間を終えるときの変換で送り確定する ()
  (let ((sekken-kana--table nil)
        (sekken-kana--end-table nil)
        (sekken-kana--max-key 1)
        (file (make-temp-file "sekken-kana-table" nil ".tsv"
                              "ka\tか\ni\tい\nne\tね\nn\tん\t\tend\n")))
    (unwind-protect
        (progn
          (sekken-kana-load-table file)
          (let ((analysis (sekken-input-analyze "nenKanI")))
            (should (equal (plist-get analysis :display) "ねn▽かn▽い"))
            (should (equal (plist-get analysis :pieces)
                           [(:kind "kana" :text "ねん")
                            (:kind "convert" :text "かん")
                            (:kind "convert" :text "い")]))
            (should (equal (plist-get analysis :commit) "ねんかんい"))))
      (delete-file file))))

(ert-deftest sekken-input/境界で終わる語は末尾の空の区間を落として送る ()
  ;; 末尾の `;' は前の語を閉じる意図しか持たないので、打たなかったものとして扱う。
  (should (equal (sekken-input-pieces "Neko;") (sekken-input-pieces "Neko")))
  (should (equal (sekken-input-pieces "'git branch;")
                 [(:kind "literal" :text "git branch")]))
  (should (equal (sekken-input-pieces "'emacs;") [(:kind "literal" :text "emacs")]))
  (should (equal (sekken-input-pieces "Neko/") [(:kind "convert" :text "ねこ")]))
  ;; 接頭辞の印は残し、`お>' の見出しで引けるようにする。
  (should (equal (sekken-input-pieces "O>") [(:kind "convert" :text "お" :prefix t)]))
  (should (equal (sekken-input-pieces "Nek;") [(:kind "convert" :text "ねk")]))
  (should (equal (sekken-input-pieces "nek'") [(:kind "kana" :text "ねk")]))
  ;; 境界だけなら何も残らない。
  (should (equal (sekken-input-pieces ";") []))
  (should (equal (sekken-input-pieces ">") []))
  (should (equal (sekken-input-commit "'git branch;") "git branch"))
  (should (equal (sekken-input-commit "neko'") "ねこ"))
  (should-not (sekken-input-converts-p "'emacs;"))
  ;; 表示は境界が開いていることを示したまま。
  (should (equal (sekken-input-display "Neko;") "▽ねこ▽")))

(ert-deftest sekken-input/変換境界の有無を判定する ()
  (should (sekken-input-has-boundary-p "Neko"))
  (should (sekken-input-has-boundary-p ";neko"))
  (should (sekken-input-has-boundary-p "semi;;;koron"))
  (should-not (sekken-input-has-boundary-p "neko"))
  (should-not (sekken-input-has-boundary-p "semi;;koron")))

(ert-deftest sekken-input/境界の後に読みがあれば先読みする ()
  ;; 境界で終わる語も確定はできるが、先読みはせず表示に境界を残す。
  (should (sekken-input-ready-p ";neko"))
  (should (sekken-input-ready-p "Ne"))
  (should-not (sekken-input-ready-p ";"))
  (should-not (sekken-input-ready-p "Neko;"))
  (should-not (sekken-input-ready-p ";;")))

(ert-deftest sekken-input/区間を終えるときにしか決まらない末尾の間は先読みしない ()
  ;; `;kan' の n は次の打鍵で な にも ん にもなるので、`;kann' と同じ候補を見せない。
  (should-not (sekken-input-ready-p ";kan"))
  (should-not (sekken-input-ready-p "N"))
  (should-not (sekken-input-ready-p "KanJin"))
  (should (sekken-input-ready-p ";kann"))
  (should (sekken-input-ready-p ";kana"))
  (should (sekken-input-ready-p "KanJi"))
  ;; 閉じた区間や接頭辞の印は区間を終えているので先読みする。
  (should (sekken-input-ready-p "Kan>"))
  ;; 送る区間は変わらず、変換すれば ん として引く。
  (should (equal (sekken-input-pieces ";kan") [(:kind "convert" :text "かん")])))

(ert-deftest sekken-input/literal_の中の空白は綴りのまま送り_表示する ()
  (should (equal (sekken-input-pieces "Kyouha'git branch;wo")
                 [(:kind "convert" :text "きょうは")
                  (:kind "literal" :text "git branch")
                  (:kind "convert" :text "を")]))
  (should (equal (sekken-input-display "'git branch") "▽'git branch"))
  (should (equal (sekken-input-commit "'git branch") "git branch")))

(ert-deftest sekken-input/境界の直後の大文字やセミコロンは新しい区間を作らない ()
  (should (equal (sekken-input-pieces ";Kai") [(:kind "convert" :text "かい")]))
  (should (equal (sekken-input-pieces "Neko;Kai")
                 [(:kind "convert" :text "ねこ") (:kind "convert" :text "かい")]))
  (should (equal (sekken-input-pieces "Neko;;;kai")
                 [(:kind "convert" :text "ねこ;") (:kind "convert" :text "かい")]))
  (should (equal (sekken-input-pieces ";o>;kai") (sekken-input-pieces "O>Kai")))
  (should (equal (sekken-input-display ";o>;kai") "▽お>▽かい")))

(ert-deftest sekken-input/境界の直後のスラッシュはその区間を_abbrev_にする ()
  (should (equal (sekken-input-pieces "O>/emacs")
                 [(:kind "convert" :text "お" :prefix t) (:kind "abbrev" :text "emacs")]))
  (should (equal (sekken-input-pieces ";/emacs") [(:kind "abbrev" :text "emacs")])))

(ert-deftest sekken-input/スラッシュで開いた区間は綴りのまま_abbrev_で送る ()
  (should (equal (sekken-input-pieces "/emacs") [(:kind "abbrev" :text "emacs")]))
  ;; 中の大文字は境界にしない。
  (should (equal (sekken-input-pieces "Kyou/GPL;ha")
                 [(:kind "convert" :text "きょう")
                  (:kind "abbrev" :text "GPL")
                  (:kind "convert" :text "は")]))
  ;; `;' でだけ閉じ、中の `/' `'' は綴りの一部。
  (should (equal (sekken-input-pieces "/emacs;Ha")
                 [(:kind "abbrev" :text "emacs") (:kind "convert" :text "は")]))
  (should (equal (sekken-input-pieces "/emacs/Ha") [(:kind "abbrev" :text "emacs/Ha")]))
  (should (equal (sekken-input-pieces "/emacs'Ha") [(:kind "abbrev" :text "emacs'Ha")]))
  (should (equal (sekken-input-display "/emacs;ha") "▽/emacs▽は"))
  (should (sekken-input-has-boundary-p "/emacs"))
  (should (sekken-input-ready-p "/emacs"))
  (should-not (sekken-input-ready-p "/")))

(ert-deftest sekken-input/アポストロフィで開いた区間は綴りのまま_literal_で送る ()
  (should (equal (sekken-input-pieces "'emacs") [(:kind "literal" :text "emacs")]))
  ;; 中の大文字は境界にしない。
  (should (equal (sekken-input-pieces "Kyouha'Emacs;wo")
                 [(:kind "convert" :text "きょうは")
                  (:kind "literal" :text "Emacs")
                  (:kind "convert" :text "を")]))
  ;; `;' でだけ閉じ、続きは変換区間になる。中の `/' `'' は綴りの一部。
  (should (equal (sekken-input-pieces "'emacs;Ha")
                 [(:kind "literal" :text "emacs") (:kind "convert" :text "は")]))
  (should (equal (sekken-input-pieces "'emacs'Ha") [(:kind "literal" :text "emacs'Ha")]))
  (should (equal (sekken-input-pieces "'https://a.b/c;wo")
                 [(:kind "literal" :text "https://a.b/c") (:kind "convert" :text "を")]))
  (should (equal (sekken-input-display "'emacs;ha") "▽'emacs▽は"))
  (should (sekken-input-has-boundary-p "'emacs"))
  (should (sekken-input-ready-p "'emacs"))
  (should-not (sekken-input-ready-p "'")))

(ert-deftest sekken-input/二重の記号はかなの区間でその文字_1_つになる ()
  (should (equal (sekken-input-pieces "ka''na") [(:kind "kana" :text "か'な")]))
  (should-not (sekken-input-has-boundary-p "ka''na"))
  ;; `/' は abbrev の入口なので、和文の中の `/' は `//' で打つ。
  (should (equal (sekken-input-pieces "a//i") [(:kind "kana" :text "あ/い")]))
  (should (equal (sekken-input-commit "Neko//Ha") "ねこ/は"))
  (should-not (sekken-input-has-boundary-p "a//i"))
  (should (equal (sekken-input-pieces "semi;;koron") [(:kind "kana" :text "せみ;ころん")])))

(ert-deftest sekken-input/綴りのままの区間では二重のセミコロンだけがその文字_1_つになる ()
  (should (equal (sekken-input-pieces "'a;;b") [(:kind "literal" :text "a;b")]))
  (should (equal (sekken-input-pieces "'a;;;b")
                 [(:kind "literal" :text "a;") (:kind "convert" :text "b")]))
  (should (equal (sekken-input-pieces "'don't") [(:kind "literal" :text "don't")]))
  (should (equal (sekken-input-display "'don't") "▽'don't"))
  (should (equal (sekken-input-pieces "'don''t") [(:kind "literal" :text "don''t")]))
  (should (equal (sekken-input-pieces "'a//b") [(:kind "literal" :text "a//b")]))
  (should (equal (sekken-input-pieces "/a/b") [(:kind "abbrev" :text "a/b")])))

(ert-deftest sekken-input/変換表のキーは境界の文字より長く一致する ()
  ;; `z/' は ・ のキーなので、`z' の後の `/' は abbrev の入口にならない。
  (should (equal (sekken-input-pieces "nekoz/") [(:kind "kana" :text "ねこ・")]))
  (should (equal (sekken-input-display "Nekoz/Ha") "▽ねこ・▽は"))
  (should-not (sekken-input-has-boundary-p "nekoz/"))
  ;; 2 文字目の `/' にはもう `z' が無いので境界。
  (should (equal (sekken-input-display "z//") "・▽/"))
  ;; 綴りのままの区間では表を引かない。
  (should (equal (sekken-input-pieces "'z//;ha")
                 [(:kind "literal" :text "z//") (:kind "convert" :text "は")]))
  ;; 大文字はキーの一部にならない。
  (should (equal (sekken-input-display "zI") "z▽い")))

(ert-deftest sekken-input/境界の直後のアポストロフィはその区間を_literal_にする ()
  (should (equal (sekken-input-pieces "O>'emacs")
                 [(:kind "convert" :text "お" :prefix t) (:kind "literal" :text "emacs")]))
  (should (equal (sekken-input-pieces ";'emacs") [(:kind "literal" :text "emacs")])))

(ert-deftest sekken-input/辞書を引く区間が無ければエンジンに送らずに文字列にする ()
  (should (equal (sekken-input-commit "kyouha'Emacs") "きょうはEmacs"))
  (should (equal (sekken-input-commit "'don't") "don't"))
  (should (equal (sekken-input-commit "neko") "ねこ")))

(ert-deftest sekken-input/変換する区間の有無を判定する ()
  (should (sekken-input-converts-p "Neko"))
  (should (sekken-input-converts-p "/emacs"))
  (should (sekken-input-converts-p "'emacs;ha"))
  (should-not (sekken-input-converts-p "'emacs"))
  (should-not (sekken-input-converts-p "neko'emacs"))
  (should-not (sekken-input-converts-p "neko")))

(ert-deftest sekken-input/山括弧は前後の区間に接頭辞と接尾辞の印を付ける ()
  (should (equal (sekken-input-pieces "O>Kai")
                 [(:kind "convert" :text "お" :prefix t)
                  (:kind "convert" :text "かい" :suffix t)]))
  (should (equal (sekken-input-pieces "Toukyou>kaiha")
                 [(:kind "convert" :text "とうきょう" :prefix t)
                  (:kind "convert" :text "かいは" :suffix t)]))
  (should (equal (sekken-input-pieces "O>Kai>Sha")
                 [(:kind "convert" :text "お" :prefix t)
                  (:kind "convert" :text "かい" :prefix t :suffix t)
                  (:kind "convert" :text "しゃ" :suffix t)]))
  ;; 先頭の小文字には印を付けず、接尾辞の区間だけを作る。
  (should (equal (sekken-input-pieces "o>kai")
                 [(:kind "kana" :text "お") (:kind "convert" :text "かい" :suffix t)]))
  (should (equal (sekken-input-display "O>Kai") "▽お>▽かい"))
  (should (sekken-input-has-boundary-p "o>kai"))
  ;; `>' で終わる語は送る区間が手前の語と違うので先読みする。
  (should (sekken-input-ready-p "O>")))

(defun sekken-input-test--piece (field)
  "共有 fixture の `KIND:TEXT' 形の FIELD を、期待する区間の plist にする。
TEXT は空白や `:' を含みうるので、最初の `:' だけで切る。"
  (let* ((colon (string-search ":" field))
         (kind (substring field 0 colon))
         (text (substring field (1+ colon))))
    (append (list :kind (car (split-string kind "\\+" t))
                  :text text)
            (and (string-search "+prefix" kind) '(:prefix t))
            (and (string-search "+suffix" kind) '(:suffix t)))))

(defun sekken-input-test--cases ()
  "共有 fixture の (ROMAN 表示 区間...) の並び。"
  (with-temp-buffer
    (insert-file-contents
     (expand-file-name "../share/input-cases.tsv"
                       (file-name-directory
                        (symbol-file 'sekken-input-segment 'defun))))
    (let (cases)
      (dolist (line (split-string (buffer-string) "\n" t))
        (unless (string-prefix-p "#" line)
          (push (split-string line "\t") cases)))
      (nreverse cases))))

(defun sekken-input-test--shrink (roman)
  "ROMAN の末尾の 1 単位を落とした文字列。"
  (substring roman 0 (- (length roman) (sekken-input-last-unit-length roman))))

(ert-deftest sekken-input/末尾のかな_1_つ分を_1_単位にする ()
  (should (equal (sekken-input-test--shrink "kyouha") "kyou"))
  (should (equal (sekken-input-test--shrink "nekko") "nek"))
  (should (equal (sekken-input-test--shrink "nekoz/") "neko"))
  (should (equal (sekken-input-last-unit-length "") 0)))

(ert-deftest sekken-input/大文字の境界はそのかなと一緒に_1_単位にする ()
  (should (equal (sekken-input-test--shrink "NekoGa") "Neko"))
  (should (equal (sekken-input-test--shrink "Ne") "")))

(ert-deftest sekken-input/単独の境界の文字は_1_文字を_1_単位にする ()
  (should (equal (sekken-input-test--shrink "Neko;") "Neko"))
  (should (equal (sekken-input-test--shrink "Neko>") "Neko"))
  (should (equal (sekken-input-test--shrink "Neko'") "Neko"))
  (should (equal (sekken-input-test--shrink "'git;") "'git")))

(ert-deftest sekken-input/綴りのままの区間は_1_文字を_1_単位にする ()
  (should (equal (sekken-input-test--shrink "'git") "'gi"))
  (should (equal (sekken-input-test--shrink "'a''") "'a'"))
  (should (equal (sekken-input-test--shrink "/a//") "/a/"))
  (should (equal (sekken-input-test--shrink "/kyou") "/kyo")))

(ert-deftest sekken-input/二重の境界の文字は_2_文字を_1_単位にする ()
  (should (equal (sekken-input-test--shrink "ka''") "ka"))
  (should (equal (sekken-input-test--shrink "'a;;") "'a"))
  (should (equal (sekken-input-test--shrink "Neko;;") "Neko")))

(ert-deftest sekken-input/Rust_と共通の_fixture_と一致する ()
  "同じローマ字を Rust と Emacs が同じ区間に分けないと、先読みと確定がずれる。
表示は Emacs にしかないので、この表の 2 列目は Emacs だけが読む。"
  (let ((cases (sekken-input-test--cases)))
    (should (> (length cases) 30))
    (dolist (case cases)
      (let ((roman (nth 0 case)))
        (should (equal (cons roman (sekken-input-display roman))
                       (cons roman (nth 1 case))))
        (should (equal (cons roman (sekken-input-pieces roman))
                       (cons roman
                             (vconcat (mapcar #'sekken-input-test--piece
                                              (nthcdr 2 case))))))))))

(provide 'sekken-input-test)
;;; sekken-input-test.el ends here
