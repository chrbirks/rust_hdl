;;; vhdl-ls-error-list.el --- Keep the lsp-treemacs error list from blocking Emacs -*- lexical-binding: t; -*-

;; This Source Code Form is subject to the terms of the Mozilla Public
;; License, v. 2.0. If a copy of the MPL was not distributed with this file,
;; You can obtain one at http://mozilla.org/MPL/2.0/.

;; Package-Requires: ((emacs "27.1"))

;;; Commentary:

;; Once `lsp-treemacs-errors-list' has been called, `lsp-treemacs' builds
;; the whole error list again for every textDocument/publishDiagnostics
;; notification, also when the list is not shown.  A language server sends
;; one notification for each file whose diagnostics changed, so one edit in
;; a package that many files use can block Emacs for a long time.
;;
;;   (vhdl-ls-error-list-throttle-mode 1)
;;
;; makes the list refresh at most once every `vhdl-ls-error-list-delay'
;; seconds, and only while it is shown in a window.  A list that was hidden
;; is up to date again after the next notification, or after calling
;; `lsp-treemacs-errors-list'.  This is not specific to vhdl_ls: it applies
;; to the error list of every `lsp-mode' server.

;;; Code:

(defvar lsp-diagnostics-updated-hook)
(defvar lsp-treemacs-errors-buffer-name)
(declare-function lsp-treemacs-errors-list--refresh "lsp-treemacs")

(defgroup vhdl-ls-error-list nil
  "Keep the `lsp-treemacs' error list from blocking Emacs."
  :group 'tools)

(defcustom vhdl-ls-error-list-delay 0.5
  "Seconds between two refreshes of the `lsp-treemacs' error list."
  :type 'number)

(defvar vhdl-ls-error-list--timer nil
  "The timer of the next refresh, or nil if none is due.")

(defun vhdl-ls-error-list--refresh ()
  "Refresh the error list if it is shown in a window."
  (setq vhdl-ls-error-list--timer nil)
  (when (get-buffer-window lsp-treemacs-errors-buffer-name t)
    (lsp-treemacs-errors-list--refresh)))

(defun vhdl-ls-error-list--refresh-soon ()
  "Refresh the error list once, after `vhdl-ls-error-list-delay' seconds."
  (cond
   ;; `lsp-treemacs' only takes its own function off the hook
   ((not (get-buffer lsp-treemacs-errors-buffer-name))
    (remove-hook 'lsp-diagnostics-updated-hook #'vhdl-ls-error-list--refresh-soon))
   ((not vhdl-ls-error-list--timer)
    (setq vhdl-ls-error-list--timer
          (run-with-timer vhdl-ls-error-list-delay nil
                          #'vhdl-ls-error-list--refresh)))))

(defun vhdl-ls-error-list--swap (from to)
  "Put TO in place of FROM in `lsp-diagnostics-updated-hook'."
  (when (and (boundp 'lsp-diagnostics-updated-hook)
             (memq from lsp-diagnostics-updated-hook))
    (remove-hook 'lsp-diagnostics-updated-hook from)
    (add-hook 'lsp-diagnostics-updated-hook to)))

(defun vhdl-ls-error-list--throttle (&rest _)
  "Refresh the error list with a delay instead of for every notification."
  (vhdl-ls-error-list--swap #'lsp-treemacs-errors-list--refresh
                            #'vhdl-ls-error-list--refresh-soon))

;;;###autoload
(define-minor-mode vhdl-ls-error-list-throttle-mode
  "Refresh the `lsp-treemacs' error list with a delay, and only while shown.
Without this mode the list is built again for every notification
with diagnostics that a language server sends."
  :global t
  :group 'vhdl-ls-error-list
  (if vhdl-ls-error-list-throttle-mode
      (progn
        ;; `lsp-treemacs-errors-list' adds the function of `lsp-treemacs'
        ;; to the hook when it creates the list
        (advice-add 'lsp-treemacs-errors-list :after #'vhdl-ls-error-list--throttle)
        (vhdl-ls-error-list--throttle))
    (advice-remove 'lsp-treemacs-errors-list #'vhdl-ls-error-list--throttle)
    (when (timerp vhdl-ls-error-list--timer)
      (cancel-timer vhdl-ls-error-list--timer))
    (setq vhdl-ls-error-list--timer nil)
    (vhdl-ls-error-list--swap #'vhdl-ls-error-list--refresh-soon
                              #'lsp-treemacs-errors-list--refresh)))

(provide 'vhdl-ls-error-list)

;;; vhdl-ls-error-list.el ends here
