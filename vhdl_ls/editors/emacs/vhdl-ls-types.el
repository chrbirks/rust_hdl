;;; vhdl-ls-types.el --- Show the expanded type at point from vhdl_ls -*- lexical-binding: t; -*-

;; This Source Code Form is subject to the terms of the Mozilla Public
;; License, v. 2.0. If a copy of the MPL was not distributed with this file,
;; You can obtain one at http://mozilla.org/MPL/2.0/.

;; Package-Requires: ((emacs "27.1"))

;;; Commentary:

;; Ask the running vhdl_ls language server for the declaration at point and
;; its expanded type: record elements, array elements, subtype chains and
;; widths.  Hover shows the same, cut at 40 lines; this command shows all of
;; it.  Works with both `eglot' and `lsp-mode'.
;;
;;   M-x vhdl-ls-describe-type   show the type at point
;;
;; The text is shown in a posframe at point when the `posframe' package is
;; installed and `vhdl-ls-types-display' is `posframe'; it disappears with
;; the next command.  Otherwise, with a prefix argument, or when the text is
;; too long for the frame, it is shown in the buffer *vhdl-ls type*.

;;; Code:

(require 'vhdl-ls-files)

(declare-function posframe-show "posframe")
(declare-function posframe-hide "posframe")
(declare-function posframe-workable-p "posframe")

(defgroup vhdl-ls-types nil
  "Show the expanded type at point from vhdl_ls."
  :group 'tools)

(defcustom vhdl-ls-types-display 'posframe
  "Where `vhdl-ls-describe-type' shows the type.
`posframe' shows it in a child frame at point, if the `posframe'
package is available, and `buffer' in the buffer *vhdl-ls type*."
  :type '(choice (const :tag "Child frame at point" posframe)
                 (const :tag "Buffer" buffer)))

(defconst vhdl-ls-types-buffer-name "*vhdl-ls type*")

(defconst vhdl-ls-types--posframe-buffer " *vhdl-ls type posframe*")

(defun vhdl-ls-types--fontify (text)
  "Return TEXT fontified as VHDL, or TEXT if `vhdl-mode' is not available."
  (if (not (fboundp 'vhdl-mode))
      text
    (with-temp-buffer
      (insert text)
      ;; No mode hooks: they could start a language server in this buffer
      (delay-mode-hooks (vhdl-mode))
      (font-lock-ensure)
      (buffer-string))))

(defun vhdl-ls-types--hide-posframe ()
  "Hide the posframe and stop waiting for the next command."
  (remove-hook 'pre-command-hook #'vhdl-ls-types--hide-posframe)
  (when (fboundp 'posframe-hide)
    (posframe-hide vhdl-ls-types--posframe-buffer)))

(defun vhdl-ls-types--show-posframe (text)
  "Show TEXT in a posframe at point until the next command."
  (posframe-show vhdl-ls-types--posframe-buffer
                 :string text
                 :position (point)
                 :internal-border-width 1)
  (add-hook 'pre-command-hook #'vhdl-ls-types--hide-posframe))

(defun vhdl-ls-types--show-buffer (text)
  "Show TEXT in the buffer *vhdl-ls type*."
  (with-current-buffer (get-buffer-create vhdl-ls-types-buffer-name)
    (let ((inhibit-read-only t))
      (erase-buffer)
      (insert text)
      (goto-char (point-min)))
    (special-mode)
    ;; Keep the faces of the text
    (font-lock-mode -1)
    (display-buffer (current-buffer))))

(defun vhdl-ls-types--position ()
  "The file, 0-based line and character of point, as command argument."
  (unless buffer-file-name
    (user-error "This buffer does not visit a file"))
  (list :path (expand-file-name buffer-file-name)
        :line (1- (line-number-at-pos nil t))
        :character (- (point) (line-beginning-position))))

;;;###autoload
(defun vhdl-ls-describe-type (&optional in-buffer)
  "Show the declaration at point and its expanded type.
The type is shown as `vhdl-ls-types-display' says; with a prefix
argument IN-BUFFER, it is shown in the buffer *vhdl-ls type*."
  (interactive "P")
  (let* ((result (vhdl-ls-files--request "vhdl_ls.describeType"
                                         (vhdl-ls-types--position)))
         (err (vhdl-ls-files--get result "error"))
         (text (vhdl-ls-files--get result "text")))
    (when (stringp err)
      (user-error "vhdl_ls: %s" err))
    (unless (stringp text)
      (error "Unexpected answer from vhdl_ls: %S" result))
    (let ((text (vhdl-ls-types--fontify text)))
      (if (and (not in-buffer)
               (eq vhdl-ls-types-display 'posframe)
               ;; A posframe cannot be scrolled
               (< (length (split-string text "\n")) (- (frame-height) 4))
               (require 'posframe nil t)
               (posframe-workable-p))
          (vhdl-ls-types--show-posframe text)
        (vhdl-ls-types--show-buffer text)))))

(provide 'vhdl-ls-types)

;;; vhdl-ls-types.el ends here
