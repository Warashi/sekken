;;; sekken-convert-test.el --- sekken-convert のテスト -*- lexical-binding: t -*-

;; SPDX-License-Identifier: MIT
;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'sekken-convert)
(require 'sekken-test)

(defmacro sekken-convert-test--with-engine (candidates &rest body)
  "エンジン呼び出しを CANDIDATES を返す偽物に差し替えて BODY を実行する。"
  (declare (indent 1))
  `(cl-letf (((symbol-function 'sekken-server-henkan-marked)
              (lambda (_input _top) (list ,candidates))))
     (setq sekken-convert--cache nil)
     ,@body))

(ert-deftest sekken-convert/大文字が無ければひらがなに置き換える ()
  (with-temp-buffer
    (sekken-test-type "kyouha")
    (sekken-convert-test--with-engine nil
      (sekken-convert))
    (should (equal (buffer-string) "きょうは"))
    (should (= (point) (point-max)))))

(ert-deftest sekken-convert/末尾の子音は見えているとおり綴りのまま置き換える ()
  ;; overlay は「ねk」を見せているので、`C-j' もそれを入れる。
  (with-temp-buffer
    (sekken-test-type "nek")
    (sekken-convert-test--with-engine nil
      (sekken-convert))
    (should (equal (buffer-string) "ねk"))))

(ert-deftest sekken-convert/辞書を引く区間が無ければエンジンを呼ばずに置き換える ()
  (with-temp-buffer
    (sekken-test-type "kyouha'Emacs")
    (sekken-convert-test--with-engine (error "エンジンを呼んではいけない")
      (sekken-convert))
    (should (equal (buffer-string) "きょうはEmacs"))
    (should (= (point) (point-max)))))

(ert-deftest sekken-convert/境界だけの語は置き換えずに知らせる ()
  (dolist (roman '("'" ";" ">"))
    (with-temp-buffer
      (sekken-test-type roman)
      (sekken-convert-test--with-engine (error "エンジンを呼んではいけない")
        (should-error (sekken-convert) :type 'user-error))
      (should (equal (buffer-string) roman)))))

(ert-deftest sekken-convert/境界で終わる語は手前までを置き換える ()
  ;; 末尾の `;' `'' は前の区間を閉じただけなので、辞書を引く区間が無ければその場で置き換える。
  (dolist (case '(("neko'" . "ねこ") ("'git branch;" . "git branch")))
    (with-temp-buffer
      (sekken-test-type (car case))
      (sekken-convert-test--with-engine (error "エンジンを呼んではいけない")
        (sekken-convert))
      (should (equal (buffer-string) (cdr case)))))
  ;; 辞書を引く区間があれば、手前の語の候補を一覧に渡す。
  (with-temp-buffer
    (sekken-test-type "Neko;")
    (let (called)
      (sekken-convert-test--with-engine '("猫" "ねこ")
        (cl-letf (((symbol-function 'completion-in-region)
                   (lambda (start end table &optional _pred)
                     (setq called
                           (list start end
                                 (all-completions
                                  (buffer-substring-no-properties start end)
                                  table))))))
          (sekken-convert)))
      (should (equal called '(1 6 ("猫" "ねこ")))))))

(ert-deftest sekken-convert/大文字があれば候補を_completion-in-region_に渡す ()
  (with-temp-buffer
    (sekken-test-type "Neko")
    (let (called)
      (sekken-convert-test--with-engine '("猫" "ねこ")
        (cl-letf (((symbol-function 'completion-in-region)
                   (lambda (start end table &optional _pred)
                     (setq called
                           (list start end
                                 (all-completions
                                  (buffer-substring-no-properties start end)
                                  table))))))
          (sekken-convert)))
      (should (equal called '(1 5 ("猫" "ねこ")))))))

(ert-deftest sekken-convert/Emacs_標準の候補一覧から2番目以降を選べる ()
  (with-temp-buffer
    (set-window-buffer nil (current-buffer))
    (sekken-test-type "Neko")
    (sekken-convert-test--with-engine '("猫" "根子" "寝子")
      (unwind-protect
          (progn
            (sekken-convert)
            (should completion-in-region-mode)
            (minibuffer-next-completion)
            (minibuffer-next-completion)
            (completion-in-region--postch)
            (should completion-in-region-mode)
            (minibuffer-choose-completion)
            ;; 選んだ後も一覧のキーマップが残ると、行末まで TAB などを握り続ける。
            (completion-in-region--postch)
            (should-not completion-in-region-mode))
        (completion-in-region-mode -1)))
    (should (equal (buffer-string) "根子"))
    (should (null (sekken-word-bounds)))))

(ert-deftest sekken-convert/選んだ候補の末尾を確定として覚える ()
  (with-temp-buffer
    (insert "kyouha'Emacs ")
    (sekken-test-type "Neko")
    (sekken-convert-test--with-engine '("猫")
      (cl-letf (((symbol-function 'completion-in-region)
                 (lambda (start end _table &optional _pred)
                   (delete-region start end)
                   (goto-char start)
                   (insert "猫")
                   (funcall (plist-get completion-extra-properties :exit-function)
                            "猫" 'finished))))
        (sekken-convert)))
    (should (equal (buffer-string) "kyouha'Emacs 猫"))
    (should (null (sekken-word-bounds)))))

(ert-deftest sekken-convert/status_が_finished_でなくても候補が入れば語を終える ()
  ;; corfu は選んだ候補を入れて一覧を抜けるとき exact で呼ぶ。
  (with-temp-buffer
    (sekken-test-type "Neko")
    (sekken-convert-test--with-engine '("猫")
      (cl-letf (((symbol-function 'completion-in-region)
                 (lambda (start end _table &optional _pred)
                   (delete-region start end)
                   (goto-char start)
                   (insert "猫")
                   (funcall (plist-get completion-extra-properties :exit-function)
                            "猫" 'exact))))
        (sekken-convert)))
    (should (null (sekken-word-bounds)))
    (should (equal (sekken-word-finished-romans) '("Neko")))))

(ert-deftest sekken-convert/選んだ候補はエンジンに学習させる ()
  (with-temp-buffer
    (sekken-test-type "Neko")
    (let (calls)
      (cl-letf (((symbol-function 'sekken-server-adapt)
                 (lambda (pieces sentence) (push (list pieces sentence) calls))))
        (sekken-convert-test--with-engine '("猫" "根子")
          (cl-letf (((symbol-function 'completion-in-region)
                     (lambda (start end _table &optional _pred)
                       (delete-region start end)
                       (goto-char start)
                       (insert "根子")
                       (funcall (plist-get completion-extra-properties :exit-function)
                                "根子" 'finished))))
            (sekken-convert))))
      (should (equal calls '(([(:kind "convert" :text "ねこ")] "根子")))))))

;; 前後に和文が続く位置で候補を選んだときの数え直し。

(defun sekken-convert-test--choose (before after roman choice)
  "BEFORE と AFTER の間で ROMAN を打って CHOICE を選び、数え直しに送った文のリストを返す。"
  (with-temp-buffer
    (insert before after)
    (goto-char (1+ (length before)))
    (sekken-test-type roman)
    (let (learned)
      (cl-letf (((symbol-function 'sekken-server-adapt) #'ignore)
                ((symbol-function 'sekken-server-learn-async)
                 (lambda (sentences) (push sentences learned))))
        (sekken-convert-test--with-engine (list choice)
          (cl-letf (((symbol-function 'completion-in-region)
                     (lambda (start end _table &optional _pred)
                       (delete-region start end)
                       (goto-char start)
                       (insert choice)
                       (funcall (plist-get completion-extra-properties :exit-function)
                                choice 'finished))))
            (sekken-convert))))
      (nreverse learned))))

(ert-deftest sekken-convert/文の途中で選んだ語はその文ごと数え直す ()
  (should (equal (sekken-convert-test--choose "江戸時代の" "をする。" "Koushou" "工廠")
                 '(("江戸時代の工廠をする。")))))

(ert-deftest sekken-convert/段落の外の文は数え直さない ()
  (should (equal (sekken-convert-test--choose "前の段落。\n\n江戸時代の" "をする。\n\n次の段落。"
                                              "Koushou" "工廠")
                 '(("江戸時代の工廠をする。")))))

(ert-deftest sekken-convert/同じ語を含む別の文は数え直さない ()
  (should (equal (sekken-convert-test--choose "工廠を見た。江戸時代の" "をする。工廠は古い。"
                                              "Koushou" "工廠")
                 '(("江戸時代の工廠をする。")))))

(ert-deftest sekken-convert/折り返した文はつなぎ直して数え直す ()
  (should (equal (sekken-convert-test--choose "前の文。江戸時代\nの" "をする\nことにした。"
                                              "Koushou" "工廠")
                 '(("江戸時代の工廠をすることにした。")))))

(ert-deftest sekken-convert/句読点の後に続けて打った語は数え直さない ()
  (should (null (sekken-convert-test--choose "前の文。" "" "Neko" "猫"))))

(ert-deftest sekken-convert/。で終わっていない文は数え直さない ()
  (should (null (sekken-convert-test--choose "江戸時代の" "をする" "Koushou" "工廠"))))

(ert-deftest sekken-convert/かなと綴りに置き換えた末尾を確定として覚える ()
  (with-temp-buffer
    (sekken-test-type "kyouha'Emacs")
    (sekken-convert-test--with-engine nil
      (sekken-convert))
    (should (equal (buffer-string) "きょうはEmacs"))
    (should (null (sekken-word-bounds)))))

(ert-deftest sekken-convert/undo_で置き換えを取り消せば語に戻る ()
  (with-temp-buffer
    (sekken-test-type "kyouha")
    (sekken-convert-test--with-engine nil
      (sekken-convert))
    (should (null (sekken-word-bounds)))
    (delete-region 1 5)
    (insert "kyouha")
    (sekken-word-revive)
    (should (equal (sekken-word-bounds) (cons 1 7)))))

(ert-deftest sekken-convert/入力が無ければ元のキーのコマンドを実行する ()
  (with-temp-buffer
    (insert "abc ")
    (cl-letf (((symbol-function 'sekken-convert--fallback-command)
               (lambda () #'newline)))
      (sekken-convert))
    ;; `newline' は electric-indent-mode で直前の空白を消す。
    (should (equal (buffer-string) "abc\n"))))

(ert-deftest sekken-convert/補完テーブルは入力に関係なく候補を全件返す ()
  (sekken-convert-test--with-engine '("猫" "ねこ")
    (should (equal (all-completions "Neko" #'sekken-convert-table) '("猫" "ねこ")))
    (should (equal (try-completion "Neko" #'sekken-convert-table) "Neko"))
    (should (test-completion "猫" #'sekken-convert-table))))

(defmacro sekken-convert-test--with-async-engine (requests &rest body)
  "非同期のエンジン呼び出しを、要求を REQUESTS に溜めるだけの偽物にして BODY を実行する。
REQUESTS の各要素は (PIECES . ON-SUCCESS)。返事は呼び出し側が ON-SUCCESS で返す。"
  (declare (indent 1))
  `(cl-letf (((symbol-function 'sekken-server-henkan-async)
              (lambda (pieces _top on-success &optional _on-failure)
                (push (cons pieces on-success) ,requests))))
     (setq sekken-convert--cache nil
           sekken-convert--in-flight nil
           sekken-convert--wanted nil)
     ,@body))

(ert-deftest sekken-convert/先読みは候補を覚えてから知らせる ()
  (let (requests notified)
    (sekken-convert-test--with-async-engine requests
      (sekken-convert-prefetch "Neko" (lambda () (setq notified t)))
      (should (equal (car (car requests)) [(:kind "convert" :text "ねこ")]))
      (should-not notified)
      (funcall (cdr (car requests)) '("猫" "ねこ"))
      (should notified)
      (should (equal (sekken-convert-cached "Neko") '("猫" "ねこ"))))))

(ert-deftest sekken-convert/候補と一緒に区間の頭の印を覚える ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (sekken-convert-prefetch "Neko" #'ignore)
      (funcall (cdr (car requests)) '("猫" "ねこ") '(((0 . convert)) ((0 . convert))))
      (should (equal (sekken-convert-marks "Neko") '(((0 . convert)) ((0 . convert)))))
      ;; 印を返さないエンジンや、印を知らずに覚えた候補は印を持たない。
      (sekken-convert-prefetch "Ne" #'ignore)
      (funcall (cdr (car requests)) '("根"))
      (should-not (sekken-convert-marks "Ne"))
      (should-not (sekken-convert-marks "Inu"))))
  (cl-letf (((symbol-function 'sekken-server-henkan-marked)
             (lambda (_pieces _top) '(("猫") ((0 . convert))))))
    (setq sekken-convert--cache nil)
    (should (equal (sekken-convert--candidates "Neko") '("猫")))
    (should (equal (sekken-convert-marks "Neko") '(((0 . convert)))))))

(ert-deftest sekken-convert/複数の入力の候補を覚え_縮めた語も引ける ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (sekken-convert-prefetch "Ne" #'ignore)
      (funcall (cdr (car requests)) '("根"))
      (sekken-convert-prefetch "Neko" #'ignore)
      (funcall (cdr (car requests)) '("猫"))
      (should (equal (sekken-convert-cached "Ne") '("根")))
      (should (equal (sekken-convert-cached "Neko") '("猫")))
      (sekken-convert-prefetch "Ne" #'ignore)
      (should (= (length requests) 2)))))

(ert-deftest sekken-convert/同じ入力を引き直せば古い候補を捨てる ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (setq sekken-convert--cache '(("Neko") ("Ne" "根")))
      (sekken-convert-prefetch "Neko" #'ignore)
      (funcall (cdr (car requests)) '("猫"))
      (should (equal sekken-convert--cache '(("Neko" "猫") ("Ne" "根")))))))

(ert-deftest sekken-convert/覚える件数には上限がある ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (dotimes (i (1+ sekken-convert--cache-size))
        (let ((roman (format "Neko%d" i)))
          (sekken-convert-prefetch roman #'ignore)
          (funcall (cdr (car requests)) (list roman))))
      (should (= (length sekken-convert--cache) sekken-convert--cache-size))
      (should-not (sekken-convert-cached "Neko0"))
      (should (sekken-convert-cached (format "Neko%d" sekken-convert--cache-size))))))

(ert-deftest sekken-convert/覚えている入力は先読みしない ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (setq sekken-convert--cache '(("Neko" "猫")))
      (sekken-convert-prefetch "Neko" #'ignore)
      (should-not requests))))

(ert-deftest sekken-convert/飛ばしている間の入力は最後の_1_つだけ返事の後に送る ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (sekken-convert-prefetch "Ne" #'ignore)
      (sekken-convert-prefetch "Nek" #'ignore)
      (sekken-convert-prefetch "Neko" #'ignore)
      (should (= (length requests) 1))
      (funcall (cdr (car requests)) '("ね"))
      (should (= (length requests) 2))
      (should (equal (car (car requests)) [(:kind "convert" :text "ねこ")]))
      (funcall (cdr (car requests)) '("猫"))
      (should (= (length requests) 2))
      (should (equal (sekken-convert-cached "Neko") '("猫"))))))

(ert-deftest sekken-convert/返事の中で同じ入力を頼み直しても二重に送らない ()
  (let (requests)
    (sekken-convert-test--with-async-engine requests
      (sekken-convert-prefetch "Ne"
                               (lambda () (sekken-convert-prefetch "Neko" #'ignore)))
      (sekken-convert-prefetch "Neko" #'ignore)
      (funcall (cdr (car requests)) '("ね"))
      (should (= (length requests) 2))
      (should (equal sekken-convert--in-flight "Neko"))
      (should-not sekken-convert--wanted))))

(ert-deftest sekken-convert/先読みの失敗は入力を壊さずに残る ()
  ;; 自動確定はもう候補を待たないので、失敗を消すとかなのまま確定した
  ;; 理由が追えなくなる。
  (let (failures)
    (cl-letf (((symbol-function 'sekken-server-henkan-async)
               (lambda (_pieces _top _on-success on-failure)
                 (push on-failure failures))))
      (setq sekken-convert--cache nil
            sekken-convert--in-flight nil
            sekken-convert--wanted nil
            sekken-convert-last-error nil)
      (sekken-convert-prefetch "Neko" #'ignore)
      (funcall (car failures))
      (should (equal (car sekken-convert-last-error) "Neko"))
      (should (stringp (cdr sekken-convert-last-error)))
      (should-not (sekken-convert-cached "Neko"))))
  (cl-letf (((symbol-function 'sekken-server-henkan-async)
             (lambda (&rest _) (user-error "設定がありません"))))
    (setq sekken-convert--cache nil
          sekken-convert--in-flight nil
          sekken-convert--wanted nil
          sekken-convert-last-error nil)
    (sekken-convert-prefetch "Neko" #'ignore)
    (should (equal (car sekken-convert-last-error) "Neko"))
    (should (string-match-p "設定がありません" (cdr sekken-convert-last-error)))))

(ert-deftest sekken-convert/先読みが失敗すれば次の入力を送れる ()
  (let (requests failures)
    (cl-letf (((symbol-function 'sekken-server-henkan-async)
               (lambda (pieces _top _on-success on-failure)
                 (push pieces requests)
                 (push on-failure failures))))
      (setq sekken-convert--cache nil
            sekken-convert--in-flight nil
            sekken-convert--wanted nil)
      (sekken-convert-prefetch "Ne" #'ignore)
      (sekken-convert-prefetch "Nek" #'ignore)
      (funcall (car failures))
      (should-not sekken-convert--in-flight)
      (should (= (length requests) 1))
      (sekken-convert-prefetch "Neko" #'ignore)
      (should (= (length requests) 2)))))

(ert-deftest sekken-convert/先読みの起動失敗は打鍵を止めない ()
  (cl-letf (((symbol-function 'sekken-server-henkan-async)
             (lambda (&rest _) (user-error "設定がありません"))))
    (setq sekken-convert--cache nil
          sekken-convert--in-flight nil
          sekken-convert--wanted nil)
    (sekken-convert-prefetch "Neko" #'ignore)
    (should-not sekken-convert--in-flight)))

(ert-deftest sekken-convert/sticky_境界を変換候補に渡す ()
  (with-temp-buffer
    (sekken-test-type ";shokai;kougi")
    (let (called)
      (sekken-convert-test--with-engine '("初回講義")
        (cl-letf (((symbol-function 'completion-in-region)
                   (lambda (start end table &optional _pred)
                     (setq called
                           (list (buffer-substring-no-properties start end)
                                 (all-completions
                                  (buffer-substring-no-properties start end)
                                  table))))))
          (sekken-convert)))
      (should (equal called '(";shokai;kougi" ("初回講義")))))))

(ert-deftest sekken-convert/sticky_待機中は候補を出さない ()
  (with-temp-buffer
    (sekken-test-type ";")
    (sekken-convert-test--with-engine
        (error "境界だけでエンジンを呼んではならない")
      (should (equal (all-completions ";" #'sekken-convert-table) nil)))
    (should-error (sekken-convert) :type 'user-error)))

(ert-deftest sekken-convert/二重セミコロンはリテラルとして確定する ()
  (with-temp-buffer
    (sekken-test-type "semi;;koron")
    (sekken-convert-test--with-engine nil
      (sekken-convert))
    (should (equal (buffer-string) "せみ;ころん"))))

(provide 'sekken-convert-test)
;;; sekken-convert-test.el ends here
