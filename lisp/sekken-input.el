;;; sekken-input.el --- 入力中のローマ字の読み方 -*- lexical-binding: t -*-

;; SPDX-License-Identifier: MIT

;;; Commentary:
;; 入力中の語のローマ字を変換境界で分け、そこから表示・確定・送信の
;; 文字列を導く。`sekken-input-analyze' が 1 度の分割からその全部を返すので、
;; 表示と確定が別々の解析でずれない。バッファは見ず、文字列だけを相手にする。
;; どこからどこまでが語かは `sekken-word' が決める。
;; 表示用には大文字境界を ▽ で示し、かなにして返す。エンジンには
;; 同じ分割をかなにし、区間の種類を付けた列として送る。
;;
;; 境界は大文字と `;' のほか、abbrev 区間を開く `/'、綴りをそのまま出す
;; literal 区間を開く `'', 接頭辞・接尾辞の印になる `>'。abbrev と literal の
;; 区間は `;' でだけ閉じる。エンジン側
;; （sekken-rs/core/src/segment.rs）も同じ規則で分けるので、規則を変える
;; ときは両方を直す。

;;; Code:

(require 'cl-lib)
(require 'sekken-kana)
(require 'sekken-mark)
(require 'sekken-typo)
(require 'subr-x)

(cl-defstruct (sekken-input-reader (:constructor sekken-input-reader-create))
  (head "")
  segments current fresh in-spelled
  (index 0))

(defun sekken-input-segment (roman)
  "ROMAN を変換境界で分け、(HEAD . SEGMENTS) を返す。
HEAD は先頭の境界より前の文字列。SEGMENTS の各要素は plist で、:text に
小文字化したローマ字（abbrev と literal なら綴りそのまま）、`/' で開いた
区間なら :abbrev t、`'' で開いた区間なら :literal t、直後に `>' があれば
:prefix t、直前に `>' があれば :suffix t を持つ。
大文字と単独のセミコロンが境界。二重の `;' はどの区間でも、二重の `/' `''
はかなの区間でだけ、その文字 1 つのリテラルになる（`'a;;b' は a;b）。
かなの区間では変換表のキーを境界の文字より長く一致させるので、直前まで
と合わせて表のキーになる文字は境界にならない（`z/' は ・）。大文字は
常に境界で、キーの一部にはならない。
境界で開いた直後の大文字や `;' は新しい区間を作らず、その区間を続ける。
開いた直後の `/' はその区間を abbrev に、`'' は literal にする。
abbrev と literal の区間は次の `;' まで続き、中の `/' `'' と大文字は綴りの
一部にする（`'don't'）。"
  (let ((reader (sekken-input-reader-create)))
    (sekken-input-read-until reader roman (length roman))
    (cons (sekken-input-reader-head reader)
          (nreverse (if (sekken-input-reader-current reader)
                        (cons (sekken-input-reader-current reader)
                              (sekken-input-reader-segments reader))
                      (sekken-input-reader-segments reader))))))

(defun sekken-input-read-until (reader roman end)
  "READER で同じ ROMAN の続きから END の直前まで分割する。
二重の境界文字は一度に読むので、その途中の END は 1 文字越える。
空白の直前で止めれば、そこまでの区間を使って語を続けるか判定できる。"
  (cl-symbol-macrolet
      ((head (sekken-input-reader-head reader))
       (segments (sekken-input-reader-segments reader))
       (current (sekken-input-reader-current reader))
       (fresh (sekken-input-reader-fresh reader))
       (in-spelled (sekken-input-reader-in-spelled reader))
       (index (sekken-input-reader-index reader)))
    (cl-flet ((open (&rest props)
                (when current
                  (push current segments))
                (setq current (append (list :text "") props)))
              (append-text (string)
                (if current
                    (plist-put current :text (concat (plist-get current :text) string))
                  (setq head (concat head string)))))
      (while (< index end)
        (let ((char (aref roman index)))
          (cond
           ((and (not in-spelled)
                 (not (and (<= ?A char) (<= char ?Z)))
                 (sekken-kana-key-across-p
                  (if current (plist-get current :text) head) (string char)))
            (append-text (char-to-string char))
            (setq fresh nil
                  index (1+ index)))
           ((and (if in-spelled (eq char ?\;) (memq char '(?\; ?/ ?')))
                 (< (1+ index) (length roman))
                 (eq (aref roman (1+ index)) char))
            (append-text (char-to-string char))
            (setq fresh nil
                  index (+ index 2)))
           (in-spelled
            (if (eq char ?\;)
                (progn
                  (setq in-spelled nil)
                  (open)
                  (setq fresh t))
              (append-text (char-to-string char)))
            (setq index (1+ index)))
           ((and (<= ?A char) (<= char ?Z))
            (unless fresh
              (open))
            (append-text (char-to-string (+ char (- ?a ?A))))
            (setq fresh nil
                  index (1+ index)))
           ((eq char ?\;)
            (unless fresh
              (open))
            (setq fresh t
                  index (1+ index)))
           ((memq char '(?/ ?'))
            ;; 綴りのまま送る区間は `>' の印を持たない。
            (unless fresh
              (open))
            (setq current (list :text "" (if (eq char ?/) :abbrev :literal) t)
                  in-spelled t
                  fresh nil
                  index (1+ index)))
           ((eq char ?>)
            (when current
              (plist-put current :prefix t))
            (open :suffix t)
            (setq fresh t
                  index (1+ index)))
           (t
            (append-text (char-to-string char))
            (setq fresh nil
                  index (1+ index)))))))))

(defun sekken-input--settle (segmented)
  "SEGMENTED から末尾の空の区間を落として返す。
語の終わりの `;' `>' と、開いただけの `/' `'' は中身の無い区間を作るだけ
なので、打たなかったものとして扱う。前の区間の接頭辞の印は残す。"
  (let ((segments (cdr segmented)))
    (if (and segments
             (string-empty-p (plist-get (car (last segments)) :text)))
        (cons (car segmented) (butlast segments))
      segmented)))

(defun sekken-input--segment-kana (segment &optional end)
  "SEGMENT の :text をかなにする。abbrev と literal の区間は綴りのまま返す。
END なら区間を終えるときの変換（`sekken-kana-roman-to-kana-end'）を使う。"
  (let ((text (plist-get segment :text)))
    (cond
     ((or (plist-get segment :abbrev) (plist-get segment :literal)) text)
     (end (sekken-kana-roman-to-kana-end text))
     (t (sekken-kana-roman-to-kana text)))))

(defun sekken-input--kind (segment)
  "SEGMENT の種類の symbol（convert literal abbrev）。"
  (cond ((plist-get segment :abbrev) 'abbrev)
        ((plist-get segment :literal) 'literal)
        (t 'convert)))

(defun sekken-input--marked (segmented)
  "SEGMENTED をかなにし、各区間の頭の位置と種類を付けた (TEXT . MARKS) にする。
abbrev と literal の区間は綴りのまま、`>' は区間の後ろに文字として残す。
閉じただけの末尾の区間も印の位置として残し、境界が開いていることを見せる。"
  (let ((head (sekken-kana-roman-to-kana (car segmented))))
    (sekken-mark-join
     (cons (cons head (unless (string-empty-p head) 'kana))
           (mapcar (lambda (segment)
                     (cons (concat (sekken-input--segment-kana segment)
                                   (and (plist-get segment :prefix) ">"))
                           (sekken-input--kind segment)))
                   (cdr segmented))))))

(defun sekken-input--tail (segmented settled)
  "SEGMENTED から SETTLED で落とした、閉じただけの末尾の区間の種類。無ければ nil。"
  (and (not (eq settled segmented))
       (sekken-input--kind (car (last (cdr segmented))))))

(defun sekken-input-tail (roman)
  "入力中の ROMAN の閉じただけの末尾の区間の種類。無ければ nil。
表示も送信もしない入力の末尾だけを知りたいときに、解析を丸ごとせずに済ませる。"
  (let ((segmented (sekken-input-segment roman)))
    (sekken-input--tail segmented (sekken-input--settle segmented))))

(defun sekken-input--pieces (settled)
  "SETTLED をエンジンに送る区間の列にする。
先頭の小文字は kana、変換境界で始まる各部分は convert、`/' で開いた部分は
abbrev、`'' で開いた部分は literal の区間になり、`>' の印は :prefix と
:suffix で付ける。読めない英字の残った convert の区間には、直した読みの
候補（`sekken-typo-alternatives'）を :alternatives で付ける。
jsonrpc.el が JSON の配列にするようベクタで返す。"
  (let ((head (car settled))
        (pieces nil))
    (unless (string-empty-p head)
      (push (list :kind "kana" :text (sekken-kana-roman-to-kana-end head))
            pieces))
    (dolist (segment (cdr settled))
      (let* ((spelled (or (plist-get segment :abbrev) (plist-get segment :literal)))
             (alternatives (and (not spelled)
                                (sekken-typo-alternatives (plist-get segment :text)))))
        (push (append
               (list :kind (symbol-name (sekken-input--kind segment))
                     :text (sekken-input--segment-kana segment t))
               (and alternatives (list :alternatives (vconcat alternatives)))
               (and (plist-get segment :prefix) '(:prefix t))
               (and (plist-get segment :suffix) '(:suffix t)))
              pieces)))
    (vconcat (nreverse pieces))))

(defun sekken-input--commit (settled)
  "SETTLED を、候補を使わずにバッファへ入れる文字列にする。
`sekken-input--marked' と同じかなを、`>' と区間の頭の印だけ落として
つなぐ。印は見せるためのもので、バッファには入れない。"
  (concat
   (sekken-kana-roman-to-kana-end (car settled))
   (mapconcat (lambda (segment) (sekken-input--segment-kana segment t))
              (cdr settled) "")))

(defun sekken-input-analyze (roman)
  "入力中の ROMAN を 1 度だけ解析し、表示と確定の両方に使う plist を返す。
:display  overlay に見せる文字列。:marked に設定どおりの印を差したもの。
:marked   かなと各区間の頭の位置と種類の (TEXT . MARKS)（`sekken-mark'）。
:tail     閉じただけの末尾の区間があればその種類。送る区間には無いので、
          候補に印を差すときに末尾に足す。
:ready   先読みしてよいか。最後の変換境界より後に入力があり、その末尾が
          区間を終えるときの変換を待たずに決まっているか（`;kan' の n は
          待つ）、`>' の印で送る区間が手前の語のそれと変わったとき。
:converts 辞書を引く区間（convert か abbrev）があるか。無ければエンジンに
          送っても文字列をつなぐだけなので、エディタで置き換えられる。
:pieces   エンジンに送る区間のベクタ。
:commit   候補を使わずに語を置き換える文字列。表示から境界の印を落としたもの。

分けた結果の使い分けはここだけにある。表示は閉じただけの末尾の区間を
▽ として残し、確定と送信はそれを落とす（`sekken-input--settle'）。
かなはどの区間も表の最長一致そのままで、末尾の子音も表のとおりに
変換する（`nek' は「ねk」、`nekk' は「ねっk」、`neka' で「ねか」に変わる）。"
  (let* ((segmented (sekken-input-segment roman))
         (last (car (last (cdr segmented))))
         (settled (sekken-input--settle segmented))
         (marked (sekken-input--marked segmented)))
    (list :display (sekken-mark-render (car marked) (cdr marked))
          :marked marked
          :tail (sekken-input--tail segmented settled)
          :ready (and (or (and last
                               (not (string-empty-p (plist-get last :text)))
                               (equal (sekken-input--segment-kana last)
                                      (sekken-input--segment-kana last t)))
                          (plist-get (car (last (cdr settled))) :prefix))
                      t)
          :converts (and (cl-some (lambda (segment)
                                    (not (plist-get segment :literal)))
                                  (cdr settled))
                         t)
          :pieces (sekken-input--pieces settled)
          :commit (sekken-input--commit settled))))

(defun sekken-input-pieces (roman)
  "入力中の ROMAN をエンジンに送る区間のベクタにする。
表示や確定も要る呼び出し元は `sekken-input-analyze' を 1 度呼ぶ。"
  (plist-get (sekken-input-analyze roman) :pieces))

(defun sekken-input-last-unit-length (roman)
  "入力中の ROMAN の末尾の 1 単位の文字数。ROMAN が空なら 0。
かなの区間ではかな 1 つ分（`sekken-kana-last-unit-length'）で、大文字の境界は
そのかなに含める。1 文字として見える二重の境界の文字は 2、綴りのままの区間の
文字と単独の境界の文字は 1。"
  (let ((reader (sekken-input-reader-create))
        (length (length roman)))
    (if (zerop length)
        0
      (sekken-input-read-until reader roman (1- length))
      (cond
       ((> (sekken-input-reader-index reader) (1- length)) 2)
       ((sekken-input-reader-in-spelled reader) 1)
       (t
        (sekken-input-read-until reader roman length)
        (let* ((current (sekken-input-reader-current reader))
               (text (if current
                         (plist-get current :text)
                       (sekken-input-reader-head reader)))
               (unit (sekken-kana-last-unit-length text)))
          ;; 区間の文字列は二重の境界の文字を 1 文字にしているので、
          ;; ローマ字の末尾と同じ文字列のときだけかなの単位を使う。
          (if (and (> unit 1)
                   (string-suffix-p (substring text (- (length text) unit))
                                    (downcase roman)))
              unit
            1)))))))

(provide 'sekken-input)
;;; sekken-input.el ends here
