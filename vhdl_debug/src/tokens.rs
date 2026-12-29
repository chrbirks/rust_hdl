// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Source positions of tokens, from the `vhdl_syntax` tokenizer.

use vhdl_syntax::tokens::{Keyword, TokenKind, Tokenizer};

#[derive(Debug, Clone)]
pub struct Tok {
    pub kind: TokenKind,
    /// Byte range in the source.
    pub start: usize,
    pub end: usize,
    /// 1-based line of the first byte.
    pub line: u32,
    /// Lower-case text.
    pub text: String,
}

impl Tok {
    pub fn is_kw(&self, kw: Keyword) -> bool {
        self.kind == TokenKind::Keyword(kw)
    }
}

pub fn tokenize(src: &[u8]) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut pos = 0;
    let mut line = 1u32;
    let count_lines = |from: usize, to: usize, line: &mut u32| {
        *line += src[from..to].iter().filter(|b| **b == b'\n').count() as u32;
    };
    for (tok, _) in Tokenizer::new(src.iter()) {
        let trivia = tok.leading_trivia().byte_len();
        count_lines(pos, pos + trivia, &mut line);
        pos += trivia;
        let len = tok.text_len();
        if tok.kind() == TokenKind::Eof {
            break;
        }
        toks.push(Tok {
            kind: tok.kind(),
            start: pos,
            end: pos + len,
            line,
            text: String::from_utf8_lossy(&src[pos..pos + len]).to_lowercase(),
        });
        count_lines(pos, pos + len, &mut line);
        pos += len;
    }
    toks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_and_lines() {
        let src = b"entity e is\n  -- c\nend; -- x\n";
        let toks = tokenize(src);
        let end = toks.iter().find(|t| t.is_kw(Keyword::End)).unwrap();
        assert_eq!(end.line, 3);
        assert_eq!(&src[end.start..end.end], b"end");
        assert_eq!(toks.len(), 5);
    }
}
