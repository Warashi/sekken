;;; sekken-mark.el --- 入力中の語に区間の頭の印を差す -*- lexical-binding: t -*-

;; SPDX-License-Identifier: MIT

;;; Commentary:
;; 入力中の語の表示（かなでも候補でも）を (TEXT . MARKS) で持ち、見せるときだけ
;; 区間の頭に ▽ ▽/ ▽' を差す。MARKS は (位置 . 種類) の昇順の列で、位置は TEXT の
;; 先頭からの文字数、種類は kana convert literal abbrev。印は見せるためのもので、
;; 確定する文字列には入れない。

;;; Code:

(require 'seq)

(defcustom sekken-mark-kinds '(convert literal abbrev)
  "入力中の語に印を差す区間の種類。nil なら印を差さない。"
  :type '(set (const convert) (const literal) (const abbrev))
  :group 'sekken)

(defcustom sekken-mark-scope 'all
  "入力中の語のどの区間に印を差すか。
all なら全区間、last なら最後の区間だけ。last は区間を種類で絞る前に選ぶので、
最後の区間の種類が `sekken-mark-kinds' に無ければ印を差さない。"
  :type '(choice (const all) (const last))
  :group 'sekken)

(defun sekken-mark--string (kind)
  "種類 KIND の区間の頭に差す文字列。かなの区間は nil。"
  (pcase kind
    ('convert "▽")
    ('literal "▽'")
    ('abbrev "▽/")))

(defun sekken-mark-render (text marks)
  "TEXT の MARKS の位置に、設定に従って区間の頭の印を差した文字列。"
  (let ((marks (seq-filter (lambda (mark) (memq (cdr mark) sekken-mark-kinds))
                           (if (eq sekken-mark-scope 'last) (last marks) marks))))
    ;; 後ろから差すので、手前の印の位置はずれない。
    (dolist (mark (reverse marks) text)
      (setq text (concat (substring text 0 (car mark))
                         (sekken-mark--string (cdr mark))
                         (substring text (car mark)))))))

(defun sekken-mark-concat (marked rest)
  "(TEXT . MARKS) の MARKED の後ろに REST をつなぐ。"
  (let ((offset (length (car marked))))
    (cons (concat (car marked) (car rest))
          (append (cdr marked)
                  (mapcar (lambda (mark) (cons (+ offset (car mark)) (cdr mark)))
                          (cdr rest))))))

(defun sekken-mark-from-json (marks)
  "エンジンが返した 1 候補分の [[位置 種類] ...] を MARKS の列にする。"
  (mapcar (lambda (mark) (cons (aref mark 0) (intern (aref mark 1)))) marks))

(provide 'sekken-mark)
;;; sekken-mark.el ends here
