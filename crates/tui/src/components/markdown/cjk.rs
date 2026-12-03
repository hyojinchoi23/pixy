//! `emStrong` rules ported from `marked-cjk-friendly` 0.1.2 (`dist/index.js`).
//! Source: <https://github.com/tats-u/markdown-cjk-friendly>.
//!
//! Copyright (c) 2024 Tatsunori Uchino, and authors and contributors of original packages
//!
//! Permission is hereby granted, free of charge, to any person
//! obtaining a copy of this software and associated documentation
//! files (the "Software"), to deal in the Software without
//! restriction, including without limitation the rights to use,
//! copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the
//! Software is furnished to do so, subject to the following
//! conditions:
//!
//! The above copyright notice and this permission notice shall be
//! included in all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES
//! OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
//! HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
//! WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
//! FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
//! OTHER DEALINGS IN THE SOFTWARE.

use regress::Regex;

use crate::js;

const CJK: &str = r#"\u1100-\u11ff\u20a9\u2329-\u232a\u2630-\u2637\u268a-\u268f\u2e80-\u2e99\u2e9b-\u2ef3\u2f00-\u2fd5\u2ff0-\u303e\u3041-\u3096\u3099-\u30ff\u3105-\u312f\u3131-\u318e\u3190-\u31e5\u31ef-\u321e\u3220-\u3247\u3250-\ua48c\ua490-\ua4c6\ua960-\ua97c\uac00-\ud7a3\ud7b0-\ud7c6\ud7cb-\ud7fb\uf900-\ufaff\ufe10-\ufe19\ufe30-\ufe52\ufe54-\ufe66\ufe68-\ufe6b\uff01-\uffbe\uffc2-\uffc7\uffca-\uffcf\uffd2-\uffd7\uffda-\uffdc\uffe0-\uffe6\uffe8-\uffee\u{16fe0}-\u{16fe4}\u{16ff0}-\u{16ff6}\u{17000}-\u{18cda}\u{18cff}-\u{18d20}\u{18d80}-\u{18df2}\u{18e00}-\u{19191}\u{191a0}-\u{191d2}\u{1aff0}-\u{1aff3}\u{1aff5}-\u{1affb}\u{1affd}-\u{1affe}\u{1b000}-\u{1b128}\u{1b132}\u{1b150}-\u{1b152}\u{1b155}\u{1b164}-\u{1b168}\u{1b170}-\u{1b2fb}\u{1d300}-\u{1d356}\u{1d360}-\u{1d376}\u{1f1ae}\u{1f200}\u{1f202}\u{1f210}-\u{1f219}\u{1f21b}-\u{1f22e}\u{1f230}-\u{1f231}\u{1f237}\u{1f23b}\u{1f240}-\u{1f248}\u{1f260}-\u{1f265}\u{1f7da}\u{20000}-\u{3fffd}"#;

fn cjk_class(prefix: &str, suffix: &str) -> String {
    format!("{prefix}{CJK}{suffix}")
}

fn build_rdelim_ast(punct: &str, punct_space: &str, not_punct_space: &str) -> String {
    r"^[^_*]*?__[^_*]*?\*[^_*]*?(?=__)|[^*]+(?=[^*])|(?!\*)@P@(\*+)(?=[\s]|$)|@N@(\*+)(?!\*)(?=@S@|$)|(?!\*)@S@(\*+)(?=@N@)|[\s](\*+)(?!\*)(?=@P@)|(?!\*)@P@(\*+)(?!\*)(?=@P@)|@N@(\*+)(?=@N@)"
        .replace("@P@", punct)
        .replace("@S@", punct_space)
        .replace("@N@", not_punct_space)
}

fn build_rdelim_und(punct: &str, punct_space: &str, not_punct_space: &str) -> String {
    r"^[^_*]*?\*\*[^_*]*?_[^_*]*?(?=\*\*)|[^_]+(?=[^_])|(?!_)@P@(_+)(?=[\s]|$)|@N@(_+)(?!_)(?=@S@|$)|(?!_)@S@(_+)(?=@N@)|[\s](_+)(?!_)(?=@P@)|(?!_)@P@(_+)(?!_)(?=@P@)"
        .replace("@P@", punct)
        .replace("@S@", punct_space)
        .replace("@N@", not_punct_space)
}

pub(super) fn cjk_test() -> &'static Regex {
    js::regex!(&cjk_class("[", "]"), "u")
}

pub(super) fn cjk_punctuation() -> &'static Regex {
    js::regex!(&cjk_class(r"^((?![*_])[\s\p{P}\p{S}", "])"), "u")
}

pub(super) fn rdelim_ast_gfm() -> &'static Regex {
    js::regex!(
        &build_rdelim_ast(
            &cjk_class(r"(?!~)[\p{P}\p{S}", "]"),
            &cjk_class(r"(?!~)[\s\p{P}\p{S}", "]"),
            &cjk_class(r"(?:[^\s\p{P}\p{S}", r"]|~)"),
        ),
        "u"
    )
}

pub(super) fn rdelim_und() -> &'static Regex {
    js::regex!(
        &build_rdelim_und(
            &cjk_class(r"[\p{P}\p{S}", "]"),
            &cjk_class(r"[\s\p{P}\p{S}", "]"),
            &cjk_class(r"[^\s\p{P}\p{S}", "]"),
        ),
        "u"
    )
}
