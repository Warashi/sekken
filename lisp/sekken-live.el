;;; sekken-live.el --- 打鍵に合わせて 1 位候補を見せるライブ変換 -*- lexical-binding: t -*-

;; SPDX-License-Identifier: MIT

;;; Commentary:
;; 打鍵のたびに入力中の語の候補を先読みし、overlay に 1 位候補を見せる。
;; 候補がまだ無い間は、覚えている先頭部分の 1 位候補に残りのかなを
;; 繋いで見せ、かなに戻さない。それも無い間と、辞書を引く区間の無い
;; 語は、かな（と綴りのままの英字）を見せる。
;;
;; 確定の打鍵は無い。語を続けるコマンド（文字の挿入、後退削除、undo、
;; 候補一覧が出ている間の一覧のキーマップのコマンド）以外のコマンドは、走る前に見せていた
;; ものをバッファに入れる。入れるのは見せていたものと同じで、候補がまだ
;; 届いていなければかなのまま確定し、新しい変換は待たない。境界の ▽ は
;; 見せるだけでバッファには入れない。送信・保存・バッファの切り替えのようにポイントを動かさず
;; 入力を持ち去る経路も、これで確定を通る。語を続けるコマンドは走った
;; 後にポイントが語の末尾から離れていれば確定し、語を伸ばす・縮める
;; 打鍵と、語が置き換わったコマンドでは何もしない。1 位以外を選ぶには
;; `sekken-convert' を使う。

;;; Code:

(require 'sekken-convert)
(require 'sekken-input)
(require 'sekken-word)
(require 'sekken-overlay)

(defun sekken-live--spelled-open-p (roman)
  "ROMAN が `/' か `'' で開いた綴りのままの区間の中で終わっているか。"
  (let ((last (car (last (cdr (sekken-input-segment roman))))))
    (and last (or (plist-get last :abbrev) (plist-get last :literal)) t)))

(defun sekken-live--base (roman)
  "ROMAN の候補が届くまで代わりに見せる (先頭部分 . 1 位候補)。無ければ nil。
候補を覚えている最も長い先頭部分を選ぶ。変換表のキーの途中で切れる先頭部分
（`Nekog' + `a' の `ga'）と、綴りのままの区間の途中で終わる先頭部分は、残りを
独立に解析すると綴りがかなに化けるので選ばない。"
  (let ((length (1- (length roman)))
        base)
    (while (and (> length 0) (not base))
      (let* ((prefix (substring roman 0 length))
             (candidate (car (sekken-convert-cached prefix))))
        (when (and candidate
                   (not (sekken-kana-key-across-p (downcase prefix)
                                                  (substring roman length)))
                   (not (sekken-live--spelled-open-p prefix)))
          (setq base (cons prefix candidate))))
      (setq length (1- length)))
    base))

(defun sekken-live--render (roman analysis)
  "入力中の ROMAN の (見せる文字列 . 確定する文字列)。ANALYSIS は ROMAN の解析結果。
候補を覚えていれば 1 位候補。無ければ、覚えている先頭部分の 1 位候補に残りを
繋ぐ。それも無ければ解析したかな。どちらの文字列も同じ選び方から導くので、
見えているものと確定するものは境界の印の有無しか違わない。印はどれも
(TEXT . MARKS) から同じ設定で差す（`sekken-mark'）。
先頭部分の残りは別の入力なので、そこだけ解析し直す。"
  (let ((candidate (car (sekken-convert-cached roman))))
    (if candidate
        (cons (sekken-live--show
               (sekken-live--marked roman candidate (plist-get analysis :tail)))
              candidate)
      (let ((base (sekken-live--base roman)))
        (if base
            (let ((rest (sekken-input-analyze
                         (substring roman (length (car base))))))
              (cons (sekken-live--show
                     (sekken-mark-concat
                      (sekken-live--marked
                       (car base) (cdr base)
                       ;; 閉じただけの区間は境界の記号でしか終わらないので、
                       ;; 長い先頭部分を打鍵ごとに分け直さずに済ませる。
                       (and (memq (aref (car base) (1- (length (car base))))
                                  '(?\; ?' ?/ ?>))
                            (sekken-input-tail (car base))))
                      (plist-get rest :marked)))
                    (concat (cdr base) (plist-get rest :commit))))
          (cons (plist-get analysis :display)
                (plist-get analysis :commit)))))))

(defun sekken-live--marked (roman candidate tail)
  "ROMAN の 1 位候補 CANDIDATE に区間の頭の印を付けた (TEXT . MARKS)。
印はエンジンが返したもの。TAIL は ROMAN の閉じただけの末尾の区間の種類で、
エンジンに送っていないので、その印を末尾に足す。"
  (cons candidate
        (append (car (sekken-convert-marks roman))
                (and tail (list (cons (length candidate) tail))))))

(defun sekken-live--show (marked)
  "(TEXT . MARKS) の MARKED に設定どおりの印を差した、見せる文字列。"
  (sekken-mark-render (car marked) (cdr marked)))

(defun sekken-live--prefetch (roman analysis)
  "辞書を引く ROMAN の候補を先読みし、届いたらこのバッファの overlay を張り直す。
ANALYSIS は ROMAN の解析結果。"
  (when (and (plist-get analysis :converts)
             (plist-get analysis :ready))
    (let ((buffer (current-buffer)))
      (sekken-convert-prefetch
       roman
       (lambda ()
         (when (buffer-live-p buffer)
           (with-current-buffer buffer
             (sekken-live-update))))))))

(defun sekken-live-update ()
  "ポイント直前の語に合わせて overlay を張り直し、候補が無ければ先読みする。
見せるものと先読みの可否は同じ解析から導く。"
  (let ((bounds (sekken-word-bounds)))
    (if (null bounds)
        (sekken-overlay-clear)
      (let* ((start (car bounds))
             (end (cdr bounds))
             (roman (buffer-substring-no-properties start end))
             (analysis (sekken-input-analyze roman)))
        (sekken-overlay-show start end (car (sekken-live--render roman analysis)))
        (sekken-live--prefetch roman analysis)))))

(defcustom sekken-live-continue-commands
  '(sekken-im-self-insert self-insert-command
    sekken-delete-backward delete-backward-char backward-delete-char-untabify
    sekken-convert undo undo-redo undo-only
    universal-argument universal-argument-more
    digit-argument negative-argument)
  "入力中の語を続けるので、走る前に確定しないコマンド。
これに加えて、そのバッファで DEL と backspace に割り当てられたコマンドも
後退削除として語を続ける（`sekken-live-continue-p'）。それ以外のコマンドは、
ポイントを動かさなくても走る前に語を確定する。"
  :type '(repeat function)
  :group 'sekken)

(defun sekken-live--completion-command-p (command)
  "completion-in-region の候補一覧が出ていて、COMMAND が一覧のキーマップにあるか。
一覧を動く・絞る・閉じるコマンドは corfu のような UI ごとに違うので、名前
ではなく、UI が `minor-mode-overriding-map-alist' に入れたキーマップで見る。
`keyboard-quit' を張り替えた閉じるコマンドもあるので、remap も見る。"
  (when completion-in-region-mode
    (let* ((map (or (alist-get 'completion-in-region-mode
                               minor-mode-overriding-map-alist)
                    completion-in-region-mode-map))
           (remap (lookup-key map [remap])))
      (and (or (where-is-internal command (list map) t)
               (and (keymapp remap)
                    (where-is-internal command (list remap) t)))
           t))))

(defun sekken-live-continue-p (command)
  "COMMAND が入力中の語を続けるか。
候補一覧のキーマップにあるか（`sekken-live--completion-command-p'）、
`sekken-live-continue-commands' にあるか、このバッファで DEL か backspace に
割り当てられていれば続ける。`sekken-mode-map' より優先されるキーマップ
（`emulation-mode-map-alists' など）が後退削除を別のコマンドに張り替えても、
キーで見れば漏れない。"
  (or (sekken-live--completion-command-p command)
      (memq command sekken-live-continue-commands)
      (eq command (key-binding [?\d]))
      (eq command (key-binding [backspace]))))

(defun sekken-live--result (roman &optional analysis)
  "確定で ROMAN を置き換える文字列。置き換えないなら nil。
ANALYSIS は ROMAN の解析結果で、無ければここで解析する。
走る前に見えていたものをそのまま入れる。候補がまだ届いていなくても新しい
変換は待たず、見えていたかなのまま確定する。確定は保存・送信の直前にも
通るので、そこでエンジンの応答を待たない方を選ぶ。
境界だけの語（読みが無い語）は nil。"
  (let ((analysis (or analysis (sekken-input-analyze roman))))
    (unless (seq-empty-p (plist-get analysis :pieces))
      (cdr (sekken-live--render roman analysis)))))

(defun sekken-live--learn (roman analysis text)
  "ROMAN を TEXT に確定したことをエンジンに学習させる。ANALYSIS は ROMAN の解析結果。
学習させるのはエンジンが返した候補で確定したときだけ。候補が届く前のかなや、
先頭部分の候補に残りを繋いだものは、エンジンの変換ではないので送らない。"
  (when (member text (sekken-convert-cached roman))
    (sekken-server-adapt (plist-get analysis :pieces) text)))

(defun sekken-live--commit (start end roman)
  "START から END の語 ROMAN を確定の文字列に置き換える。
ポイントが語の中にあれば置き換えた後ろに、外にあれば同じ位置に置く。
読み取り専用の文字に当たれば置き換えず、`pre-command-hook' から呼ばれても
コマンドを止めない。置き換えた文はエンジンに学習させる。"
  (let* ((analysis (sekken-input-analyze roman))
         (text (sekken-live--result roman analysis)))
    (when text
      (let ((inside (and (>= (point) start) (<= (point) end))))
        (condition-case nil
            (progn
              (save-excursion
                (goto-char start)
                (delete-region start end)
                (insert text))
              (sekken-word-finish start roman)
              (when inside
                (goto-char (+ start (length text))))
              (sekken-live--learn roman analysis text))
          (text-read-only nil))))))

(defun sekken-live-before-command ()
  "語を続けるコマンドなら入力中の語を覚え、それ以外なら確定する。`pre-command-hook' 用。"
  (if (sekken-live-continue-p this-command)
      (sekken-word-hold)
    (let ((word (sekken-word-end)))
      (when (and word (not buffer-read-only))
        (apply #'sekken-live--commit word)
        (sekken-overlay-clear)))))

(defun sekken-live-after-command ()
  "終わった語を確定し、overlay を張り直す。`post-command-hook' 用。
語が終わったかどうかは `sekken-word-settle' が決め、ここは返された語を
置き換えるだけにする。undo が確定を取り消していれば
`sekken-word-revive' が語に戻す。"
  (let ((word (sekken-word-settle)))
    (when (and word (not buffer-read-only))
      (apply #'sekken-live--commit word)))
  (sekken-word-revive)
  (sekken-live-update))

(provide 'sekken-live)
;;; sekken-live.el ends here
