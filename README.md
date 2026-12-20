# Overview

This repository contains a fast VHDL language server and analysis library written in Rust.

The speed makes the tool very pleasant to use since it loads projects really fast and does not consume a lot of ram.
A 200.000 line VHDL project is analyzed in 160 ms on my Desktop using 8 cores and only consumes 180 MByte of RAM when
loaded.

I very much appreciate help from other people especially regarding semantic analysis of VHDL. You do not need to be a
programmer to help, it is even more helpful to interpret and clarify the VHDL standard and provide minimal examples and
describe how they should work according to the standard. Further information about contributing can be found by reading
the [Contributors Guide](https://github.com/kraigher/rust_hdl/wiki/Contributor-Guide).
If you utilize AI when contributing, make sure to read our [AI Policy](./AI_POLICY.md)

[![Chat](https://img.shields.io/matrix/VHDL-LS:matrix.org)](https://matrix.to/#/#VHDL-LS:matrix.org)
[![Build Status](https://github.com/kraigher/rust_hdl/workflows/Build%20%26%20test%20all%20configs/badge.svg)](https://github.com/kraigher/rust_hdl/actions?query=workflow%3A%22Build+%26+test+all+configs%22)

## Contributors

- Maintainer: [Lukas Scheller](https://github.com/Schottkyc137)
- Founder: [Olof Kraigher](https://github.com/kraigher)

# Projects

## VHDL Language Server

[![vhdl ls crate](https://img.shields.io/crates/v/vhdl_ls.svg)](https://crates.io/crates/vhdl_ls)

### Goals

- A complete VHDL language server protocol implementation with diagnostics, navigate to symbol, find all references etc.

### Features

- Live syntax and type checking
- Checks for missing and duplicate declarations
- Supports goto-definition/declaration (also in presence of overloading)
- Supports find-references (also in presence of overloading)
- Supports goto-implementation
    - From component declaration to matching entity by default binding
    - From entity to matching component declaration by default binding
- Supports hovering symbols
- Signature help: shows the formals of a subprogram call, port map or generic map while typing
    - Lists of more than 10 formals show the formals around the current one
    - In emacs `lsp-mode` it appears after `(` and `,`; `C-S-SPC` asks for it, `M-n` and `M-p` step through overloads
- Rename symbol
- Find workspace symbols
- View/find document symbols

## When Installing it from Crate

When installing the VHDL_LS from [crates.io](https://crates.io/crates/vhdl_ls) the required  
[vhdl_libraries](https://github.com/VHDL-LS/rust_hdl/tree/master/vhdl_libraries) directory will not be installed
automatically and  
will need to be copied into the parent directory of the VHDL_LS binary manually.

## Trying it out

A language server is never used directly by the end user and it is integrated into different editor plugins. The ones I
know about are listed here.

## Use in VS Code

### VHDL-LS
Official client from [VHDL-LS](https://github.com/VHDL-LS):
- Github: [rust_hdl_vscode](https://github.com/Bochlin/rust_hdl_vscode)
- Visual Studio Marketplace: [VHDL LS](https://marketplace.visualstudio.com/items?itemName=hbohlin.vhdl-ls)

### VHDL by HGB
Client from the University of Applied Sciences Upper Austria - [Campus Hagenberg](https://fh-ooe.at/en/campus-hagenberg):
- Github: [VHDL-by-HGB](https://github.com/HSD-ESD/VHDL-by-HGB)
- Visual Studio Marketplace: [VHDL by HGB](https://marketplace.visualstudio.com/items?itemName=P2L2.vhdl-by-hgb)
- Open VSX: [VHDL by HGB](https://open-vsx.org/extension/p2l2/vhdl-by-hgb)

## Use in emacs

VHDL LS has built-in support by emacs `lsp-mode` since 2020-01-04.

It can be set up automatically by installing the package
[`vhdl-ext`](https://github.com/gmlarumbe/vhdl-ext/) and adding the
following snippet to your config:

```elisp
(require 'vhdl-ext)
(vhdl-ext-mode-setup)
(vhdl-ext-eglot-set-server 've-rust-hdl) ;`eglot' config
(vhdl-ext-lsp-set-server 've-rust-hdl)   ; `lsp' config
```

A `.el` script for creating and maintaining TOML configuration files is available [in this repo](https://github.com/bjfer/hdl-toml).

### Error list of `lsp-treemacs` in large projects

Once `lsp-treemacs-errors-list` has been called, `lsp-treemacs` builds the whole error list again for every
notification with diagnostics, also when the list is not shown. In a large project this can block Emacs for a long
time after an edit. [`vhdl_ls/editors/emacs/vhdl-ls-error-list.el`](vhdl_ls/editors/emacs/vhdl-ls-error-list.el) makes
the list refresh at most twice a second, and only while it is shown:

```elisp
(load "/path/to/rust_hdl/vhdl_ls/editors/emacs/vhdl-ls-error-list.el")
(vhdl-ls-error-list-throttle-mode 1)
```

## Installation for Neovim

### Automatic Installation

You can install `rust_hdl` automatically in Neovim using [`:Mason`](https://github.com/williamboman/mason.nvim). Within
Mason, the package is called `rust_hdl`. If you don't have `:Mason`, you can simply install the binary as previously
described.

### Automatic Configuration using `nvim-lspconfig`

[`nvim-lspconfig`](https://github.com/neovim/nvim-lspconfig) has a built in configuration
for [`vhdl_ls`](https://github.com/neovim/nvim-lspconfig/blob/master/doc/server_configurations.md#vhdl_ls)

In order to configure it, simply add

```lua
lspconfig = require('lspconfig')
lspconfig['vhdl_ls'].setup({
  on_attach = on_attach,
  capabilities = capabilities
})
```

### Manual Configuration using Neovim's built in client

Neovim provides an LSP client to the VHDL_LS language server. Download the  
VHDL_LS release. The binary must be on the path and executable (if you can run  
"vhdl_ls -h" in the terminal then you're good).

In your Neovim config.lua add the following:

```lua
function STARTVHDLLS()
  vim.lsp.start({
    name = 'vhdl_ls',
    cmd = {'vhdl_ls'},
  })
end
vim.api.nvim_set_keymap('n', '<F5>', ':lua STARTVHDLLS()<CR>', { noremap = true, silent = true })
```

Using the example above, pressing F5 while inside Neovim starts the language  
server. There are also other options, like automatically starting it when  
opening a certain file type, see the [Neovim LSP documentation](https://neovim.io/doc/user/lsp.html) for more.

## Configuration

The language server needs to know your library mapping to perform full analysis of the code. For this it uses a configuration file in the [TOML](https://github.com/toml-lang/toml) format named `vhdl_ls.toml`.

> [!NOTE]
> Read the full documentation in [the wiki](https://github.com/VHDL-LS/rust_hdl/wiki/VHDL%E2%80%90LS-Configuration)

### Example vhdl_ls.toml / Quickstart

```toml
# What standard to use. This is optional and defaults to VHDL 2008.
standard = "2008"
# The preferred case for completions.
preferred_case = "lower"
# File names are either absolute or relative to the parent folder of the vhdl_ls.toml file
[libraries]
lib2.files = [
    'pkg2.vhd',
]
lib1.files = [
    'pkg1.vhd',
    'tb_ent.vhd'
]

# Wildcards and exclude patterns are supported
lib3.files = [
    'test/*.vhd',
    'src/*.vhd',
    'src/*/*.vhd',
]
lib3.exclude = [
    'test/*_old.vhd',
]

# Libraries can be marked as third-party to disable some analysis warnings, such as unused declarations
UNISIM.files = [
    'C:\Xilinx\Vivado\2023.1\data\vhdl\src\unisims\unisim_VCOMP.vhd',
]
UNISIM.is_third_party = true

[lint]
unused = 'error' # Upgrade the 'unused' diagnostic to the 'error' severity
never_read = 'warning' # Warn about signals/variables that are assigned but never read
uninitialized = 'error' # Flag signals/variables/ports that are read but never assigned
unnecessary_work_library = false # Disable linting for the 'library work;' statement
length_mismatch = 'error' # Arrays of statically different lengths, e.g. in assignments, port maps, case choices or operands of 'and' and '='
index_out_of_range = 'error' # Static indices and slice bounds outside an array's range, e.g. a(8) on a(7 downto 0)
slice_direction_mismatch = 'error' # Slices against the array's direction, e.g. a(0 to 3) on a(7 downto 0)
```

## Debugging which files are analyzed

The `vhdl_lang` binary reads `vhdl_ls.toml` the same way the language server does and can report which files the
configuration covers. With any of these options, the project is not analyzed.

```console
$ vhdl_lang --config vhdl_ls.toml --list-analyzed          # analyzed files, grouped by library
$ vhdl_lang --config vhdl_ls.toml --list-excluded          # excluded files and the patterns responsible
$ vhdl_lang --config vhdl_ls.toml --why src/old/fifo.vhd   # explain a single file
$ vhdl_lang --config vhdl_ls.toml --why src                # files in a folder that are neither analyzed nor excluded
```

`--why` on a file prints the library patterns that include or exclude it, together with hints such as a wildcard that
stops at a folder boundary (`*` instead of `**`), an exclude pattern that matches no file or only a folder name, a
library definition replaced by a later configuration file, or a file outside the folder of `vhdl_ls.toml`. It exits with
code 1 if a queried file is not analyzed or a queried folder contains files that are neither analyzed nor excluded.

Folder scans look for `.vhd` and `.vhdl` files; pass `--ext` (repeatable) to look for other extensions. Add `--json` for
machine-readable output.

### Asking the running language server

The command line reads the configuration anew, so it shows what a freshly started server would analyze. To see what a
running server has loaded, the server offers the same reports as `workspace/executeCommand` commands:

| Command                     | Argument                                                           |
|-----------------------------|--------------------------------------------------------------------|
| `vhdl_ls.listAnalyzedFiles` | none                                                               |
| `vhdl_ls.listExcludedFiles` | none                                                               |
| `vhdl_ls.explainPath`       | a path or `file://` URI, or `{"path": ..., "extensions": [...]}`    |
| `vhdl_ls.reloadProject`     | none                                                               |

Each command returns an object with the report as data and as readable `text`.

The server follows the files on disk if the client supports watching files: it asks the client to watch `vhdl_ls.toml`
and all `.vhd` and `.vhdl` files. A file that changes or disappears is updated, and a new file that a library includes
reloads the project. Files that are open in the editor keep the text of the editor until they are closed. What the
client does not watch is not followed, typically files outside of the workspace folder, folders that the client ignores,
files with other extensions and the configuration files outside of the workspace. `vhdl_ls.reloadProject` loads the
configuration and all files from disk again for those cases.

In addition to the command line, the reports say when the state of the server is out of date:

- `config_changed` is true if a configuration file has changed on disk since the server loaded it. The report reflects
  the loaded configuration; `on_disk` holds the status of a file after a reload.
- A file that the configuration includes but that was added after the project was loaded is reported as
  `included, but not loaded`.
- A file that the server still analyzes although it was removed or is no longer matched is reported as stale.
- A file that was opened in the editor but is not part of the project is reported as analyzed in the anonymous library
  `work`.

For Emacs, [`vhdl_ls/editors/emacs/vhdl-ls-files.el`](vhdl_ls/editors/emacs/vhdl-ls-files.el) provides these commands
for both `eglot` and `lsp-mode`:

```elisp
(load "/path/to/rust_hdl/vhdl_ls/editors/emacs/vhdl-ls-files.el")
;; M-x vhdl-ls-explain-file        explain the file of the current buffer (C-u: ask for a file)
;; M-x vhdl-ls-explain-directory   files in a folder that are neither analyzed nor excluded
;; M-x vhdl-ls-list-analyzed-files
;; M-x vhdl-ls-list-excluded-files
;; M-x vhdl-ls-reload-project      load the configuration and all files from disk again
```

Call them from a buffer that is connected to `vhdl_ls`.

## Expanded types

Hovering a signal, variable, constant, port, generic, record element, alias, mode view, type or subtype shows its
declaration followed by the expanded type: the elements of records and arrays, what subtypes and aliases resolve to,
and widths.

```
signal bus_s : axi_t;

bus_s : axi_t                                          -- 74 bits + 2 unsized
├─ aw    : aw_t                                        -- 41 bits
│  ├─ addr  : addr_t = std_logic_vector(31 downto 0)   -- 32 bits
│  ├─ len   : unsigned(C_LEN_W - 1 downto 0)           -- 8 bits
│  └─ valid : std_logic
├─ data  : word_array_t(0 to 3) = array (natural range <>) of word_t  -- 32 bits
│  └─ element : word_t = std_logic_vector(7 downto 0)  -- 8 bits
├─ state : state_t = (idle, busy, done)
├─ count : natural
└─ ready : boolean
```

Types from the libraries `std` and `ieee` are not expanded. Widths count `bit`, `boolean` and `std_ulogic` as one bit
and stay symbolic when they depend on generics (`-- 2*G_W + 9 bits`). The total `N bits + k unsized + m unknown`
counts separately the scalars that have no width defined by the language (integers, user enumerations, reals,
access types, …) and the parts whose width could not be worked out, such as a range that calls a function. The tree is
only added when it tells more than the declaration, and is cut at 40 lines in the hover.

A VHDL-2019 mode view, and a port that has one, also show the mode of each element. For the converse of a view the
modes are those seen from the other side:

```
port s_axis : view axis_v'converse of axis_t;

s_axis : view axis_v'converse of axis_t        -- 38 bits + 1 unsized
├─ tdata  : in std_logic_vector(31 downto 0)   -- 32 bits
├─ tvalid : in std_logic
├─ tready : out std_logic
└─ meta   : view meta_v'converse of meta_t     -- 4 bits + 1 unsized
   ├─ id    : in std_logic_vector(3 downto 0)  -- 4 bits
   └─ state : in state_t = (idle, busy, done)
```

The command `vhdl_ls.describeType` gives the full tree. Its argument is `{"path": ..., "line": ..., "character": ...}`
with a 0-based LSP position; it returns `text` (the declaration and the tree), `declaration` and `tree` (the nodes with
`label`, `mode`, `subtype`, `resolved`, `bits` and `children`, or null), or `error` and `text`.

For Emacs, [`vhdl_ls/editors/emacs/vhdl-ls-types.el`](vhdl_ls/editors/emacs/vhdl-ls-types.el) calls it for point:

```elisp
(add-to-list 'load-path "/path/to/rust_hdl/vhdl_ls/editors/emacs")
(require 'vhdl-ls-types)
;; M-x vhdl-ls-describe-type   show the type at point (C-u: in the buffer *vhdl-ls type*)
```

The text is shown in a child frame at point if the `posframe` package is installed, and disappears with the next
command; a tree that is too long for the frame goes to the buffer instead. Set `vhdl-ls-types-display` to `buffer` to
always use the buffer. lsp-ui-doc cuts the hover popup at `lsp-ui-doc-max-height` lines (13 by default), so raise
that variable to see larger trees in the popup.

## Ignoring errors

You can use the comment-pair `-- vhdl_ls off` and `-- vhdl_ls on` to conditionally disable and re-enable parsing of
source code. This can be helpful to ignore errors from correct code that vhdl_ls does not yet support, i.e., PSL
statements or certain VHDL-2019 constructs.

```vhdl
library ieee;
    use ieee.std_logic_1164.all;

entity ent is
    port (
       clk : in std_logic
    );
end entity;

architecture arch of ent is
begin
    -- vhdl_ls off
    default clock is rising_edge(clk);
    -- vhdl_ls on
end architecture;
```

## As an LSP-client developer how should I integrate VHDL-LS?

I recommend that the `lsp-client` polls GitHub and downloads
the [latest](https://github.com/VHDL-LS/rust_hdl/releases/latest) VHDL-LS release from GitHub.

VHDL-LS has frequent releases and the automatic update ensures minimal maintenance for the `lsp-client` developer as
well as ensuring the users are not running and outdated version.

## VHDL Language Frontend

[![vhdl language frontend crate](https://img.shields.io/crates/v/vhdl_lang.svg)](https://crates.io/crates/vhdl_lang)

### Goals

- This project aims to provide a fully featured open source VHDL frontend that is easy to integrate into other tools.
- A design goal of the frontend is to be able to recover from syntax errors such that it is useful for building a
  language server.
- Analysis order must be automatically computed such that the user does not have to maintain a compile order.
- Comments will be part of the AST to support document generation.
- Separate parsing from semantic analysis to allow code formatting on non-semantically correct code.

## Building the project locally

1) Make sure that you have the [Rust toolchain](https://www.rust-lang.org/tools/install) installed.
   This repository always follows the latest toolchain in the `stable` channel.
2) Run `cargo install --path vhdl_lang` to install the language frontend. Run instead `cargo install --path vhdl_ls`
   to install the language server.
3) Make sure that the default libraries are available at a visible path. Search paths are, for example,
   `/usr/lib/rust_hdl/vhdl_libraries` or `/usr/local/lib/rust_hdl/vhdl_libraries`.
4) Run the command `vhdl_lang` or `vhdl_ls` to run the language front-end binary or the language server

**Testing the Language Server**

For checking the language server, [rust_hdl_vscode](https://github.com/VHDL-LS/rust_hdl_vscode) is recommended.
To instruct the extension to use the new binary, instead of a downloaded one, go to the extension settings and set
the Language server location to `systemPath`. To specify the exact path, set it to `user` and set Language Server User
Path to the path that points to the `vhdl_ls` binary.
