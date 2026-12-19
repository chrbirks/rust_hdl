;;; vhdl-ls-files.el --- Ask vhdl_ls which files it analyzes -*- lexical-binding: t; -*-

;; This Source Code Form is subject to the terms of the Mozilla Public
;; License, v. 2.0. If a copy of the MPL was not distributed with this file,
;; You can obtain one at http://mozilla.org/MPL/2.0/.

;; Package-Requires: ((emacs "27.1"))

;;; Commentary:

;; Commands that ask the running vhdl_ls language server which files it
;; analyzes and why.  They work with both `eglot' and `lsp-mode' and must
;; be called from a buffer that is connected to vhdl_ls.
;;
;;   M-x vhdl-ls-explain-file       why is this file (not) analyzed?
;;   M-x vhdl-ls-explain-directory  files that are neither analyzed nor excluded
;;   M-x vhdl-ls-list-analyzed-files
;;   M-x vhdl-ls-list-excluded-files
;;   M-x vhdl-ls-reload-project     load the configuration and all files again
;;
;; The server also reports when vhdl_ls.toml has changed on disk since it
;; was loaded, and when files were added or removed since then.

;;; Code:

(require 'jsonrpc)
(require 'subr-x)

(declare-function eglot-current-server "eglot")
(declare-function lsp-request "lsp-mode")
(declare-function lsp-workspaces "lsp-mode")

(defgroup vhdl-ls-files nil
  "Ask vhdl_ls which files it analyzes."
  :group 'tools)

(defcustom vhdl-ls-files-extensions nil
  "File extensions that `vhdl-ls-explain-directory' looks for.
A list of strings such as (\"vhd\" \"vhdl\" \"vho\").  If nil, the
server uses its default, \"vhd\" and \"vhdl\"."
  :type '(repeat string))

(defconst vhdl-ls-files-buffer-name "*vhdl-ls files*")

(defun vhdl-ls-files--request (command &rest arguments)
  "Send the workspace command COMMAND with ARGUMENTS to vhdl_ls.
Return the result of the command."
  (let ((params (list :command command :arguments (vconcat arguments))))
    (cond
     ((and (fboundp 'eglot-current-server) (eglot-current-server))
      (jsonrpc-request (eglot-current-server) :workspace/executeCommand params))
     ((and (bound-and-true-p lsp-mode) (lsp-workspaces))
      (lsp-request "workspace/executeCommand" params))
     (t (user-error "This buffer is not connected to vhdl_ls by eglot or lsp-mode")))))

(defun vhdl-ls-files--get (result key)
  "Return the value of KEY, a string, in the command RESULT.
The result is a plist with `eglot', and a hash table or a plist
with `lsp-mode'."
  (if (hash-table-p result)
      (gethash key result)
    (plist-get result (intern (concat ":" key)))))

(defun vhdl-ls-files--show (result)
  "Show the text of the command RESULT in a buffer."
  (let ((text (vhdl-ls-files--get result "text")))
    (unless (stringp text)
      (error "Unexpected answer from vhdl_ls: %S" result))
    (with-current-buffer (get-buffer-create vhdl-ls-files-buffer-name)
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert text)
        (goto-char (point-min)))
      (special-mode)
      (display-buffer (current-buffer)))))

;;;###autoload
(defun vhdl-ls-explain-file (file)
  "Show why FILE is analyzed, excluded or not listed by vhdl_ls.
Interactively, explain the file of the current buffer; with a
prefix argument, ask for the file."
  (interactive
   (list (if (or current-prefix-arg (not buffer-file-name))
             (read-file-name "Explain file: " nil nil t)
           buffer-file-name)))
  (vhdl-ls-files--show
   (vhdl-ls-files--request "vhdl_ls.explainPath"
                           (list :path (expand-file-name file)))))

;;;###autoload
(defun vhdl-ls-explain-directory (directory)
  "Show the files below DIRECTORY that vhdl_ls neither analyzes nor excludes.
The file extensions to look for are `vhdl-ls-files-extensions'."
  (interactive "DExplain directory: ")
  (vhdl-ls-files--show
   (vhdl-ls-files--request
    "vhdl_ls.explainPath"
    (append (list :path (directory-file-name (expand-file-name directory)))
            (when vhdl-ls-files-extensions
              (list :extensions (vconcat vhdl-ls-files-extensions)))))))

;;;###autoload
(defun vhdl-ls-list-analyzed-files ()
  "List the files that the running vhdl_ls server has loaded, by library."
  (interactive)
  (vhdl-ls-files--show (vhdl-ls-files--request "vhdl_ls.listAnalyzedFiles")))

;;;###autoload
(defun vhdl-ls-list-excluded-files ()
  "List the files that the configuration of vhdl_ls excludes, with the patterns."
  (interactive)
  (vhdl-ls-files--show (vhdl-ls-files--request "vhdl_ls.listExcludedFiles")))

;;;###autoload
(defun vhdl-ls-reload-project ()
  "Make vhdl_ls load its configuration and all files from disk again.
Files that are open in the editor keep their buffer text.  Use this
for changes that the server is not told about, such as files outside
of the workspace folder."
  (interactive)
  (message "%s"
           (string-trim
            (vhdl-ls-files--get
             (vhdl-ls-files--request "vhdl_ls.reloadProject") "text"))))

(provide 'vhdl-ls-files)

;;; vhdl-ls-files.el ends here
