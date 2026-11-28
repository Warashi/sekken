;;; sekken-mark-test.el --- sekken-mark のテスト -*- lexical-binding: t -*-

;; SPDX-License-Identifier: MIT
;;; Code:

(require 'ert)
(require 'sekken-mark)

(defconst sekken-mark-test--marks
  '((0 . kana) (2 . convert) (3 . abbrev) (8 . convert) (9 . literal) (12 . convert))
  "`sekken-mark-test--text' の区間の頭。")

(defconst sekken-mark-test--text "それはEmacsとvimを")

(ert-deftest sekken-mark/既定では全区間の頭に種類の印を差す ()
  (should (equal (sekken-mark-render sekken-mark-test--text sekken-mark-test--marks)
                 "それ▽は▽/Emacs▽と▽'vim▽を")))

(ert-deftest sekken-mark/かなの区間には印を差さない ()
  (should (equal (sekken-mark-render "ねこ" '((0 . kana))) "ねこ")))

(ert-deftest sekken-mark/印を差す種類を選べる ()
  (let ((sekken-mark-kinds '(literal abbrev)))
    (should (equal (sekken-mark-render sekken-mark-test--text sekken-mark-test--marks)
                   "それは▽/Emacsと▽'vimを")))
  (let ((sekken-mark-kinds nil))
    (should (equal (sekken-mark-render sekken-mark-test--text sekken-mark-test--marks)
                   sekken-mark-test--text))))

(ert-deftest sekken-mark/最後の区間だけに印を差せる ()
  (let ((sekken-mark-scope 'last))
    (should (equal (sekken-mark-render sekken-mark-test--text sekken-mark-test--marks)
                   "それはEmacsとvim▽を"))
    ;; 最後の区間の種類が選ばれていなければ、手前の区間にも差さない。
    (let ((sekken-mark-kinds '(literal)))
      (should (equal (sekken-mark-render sekken-mark-test--text sekken-mark-test--marks)
                     sekken-mark-test--text)))))

(ert-deftest sekken-mark/末尾と同じ位置の印も差す ()
  ;; `;' で閉じただけの末尾の区間は、文字列の終わりに印だけが残る。
  (should (equal (sekken-mark-render "ねこ" '((0 . convert) (2 . convert))) "▽ねこ▽")))

(ert-deftest sekken-mark/後ろにつないだ文字列の印は位置をずらす ()
  (should (equal (sekken-mark-concat '("猫" (0 . convert)) '("が" (0 . convert)))
                 '("猫が" (0 . convert) (1 . convert)))))

(ert-deftest sekken-mark/部分をつないで各部分の頭に印を置く ()
  (should (equal (sekken-mark-join '(("きょう" . kana) ("は" . convert) ("emacs" . abbrev)))
                 '("きょうはemacs" (0 . kana) (3 . convert) (4 . abbrev))))
  (should (equal (sekken-mark-join '(("" . nil) ("お>" . convert)))
                 '("お>" (0 . convert))))
  (should (equal (sekken-mark-join nil) '(""))))

(ert-deftest sekken-mark/エンジンの応答の印を読む ()
  (should (equal (sekken-mark-from-json [[0 "kana"] [3 "convert"]])
                 '((0 . kana) (3 . convert)))))

(provide 'sekken-mark-test)
;;; sekken-mark-test.el ends here
