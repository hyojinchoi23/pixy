use std::cell::Cell;

use pixy_codemode::ScriptEvaluator;
use serde_json::Value;

use super::highlight_js_languages::LANGUAGES;
use super::syntax_highlight::HighlightEngine;

const CORE_SOURCE: &str = include_str!("../../vendor/highlight.js/core.js");

const EAGER_LANGUAGES: [&str; 21] = [
    "python",
    "java",
    "go",
    "javascript",
    "json",
    "cpp",
    "typescript",
    "php",
    "ruby",
    "c",
    "csharp",
    "nix",
    "bash",
    "rust",
    "scala",
    "kotlin",
    "swift",
    "dart",
    "groovy",
    "perl",
    "lua",
];

const STACK_BYTES: usize = 1024 * 1024;

fn module_source(source: &str) -> String {
    format!(
        "(function(){{var module={{exports:{{}}}};var exports=module.exports;\n{source}\n;return module.exports;}})()"
    )
}

fn js_string(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

/// highlight.js 10.7.3, the version the original pins, run in QuickJS (ADR-016). The sources are the
/// original package's files, so the emitted markup matches the original's.
pub struct HighlightJsEngine {
    evaluator: ScriptEvaluator,
    all_languages_loaded: Cell<bool>,
}

impl HighlightJsEngine {
    pub fn new() -> Result<Self, String> {
        let evaluator =
            ScriptEvaluator::new(None, STACK_BYTES).map_err(|error| error.to_string())?;
        evaluator
            .eval(
                &format!("var hljs = {};", module_source(CORE_SOURCE)),
                "highlight.js",
            )
            .map_err(|error| error.to_string())?;
        let engine = Self {
            evaluator,
            all_languages_loaded: Cell::new(false),
        };
        for name in EAGER_LANGUAGES {
            engine.register(name)?;
        }
        Ok(engine)
    }

    fn register(&self, name: &str) -> Result<(), String> {
        let (_, source) = LANGUAGES
            .iter()
            .find(|(registered, _)| *registered == name)
            .ok_or_else(|| format!("Unknown highlight.js language: {name}"))?;
        self.evaluator
            .eval(
                &format!(
                    "hljs.registerLanguage({}, {});",
                    js_string(name),
                    module_source(source)
                ),
                name,
            )
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// Registers every grammar the package ships, the way `highlight.js/lib/index.js` does.
    pub fn load_all_languages(&self) -> Result<(), String> {
        if self.all_languages_loaded.get() {
            return Ok(());
        }
        for (name, _) in LANGUAGES {
            self.register(name)?;
        }
        self.all_languages_loaded.set(true);
        Ok(())
    }
}

impl HighlightEngine for HighlightJsEngine {
    fn highlight(
        &self,
        code: &str,
        language: Option<&str>,
        ignore_illegals: bool,
        language_subset: Option<&[String]>,
    ) -> Result<String, String> {
        let source = match language.filter(|language| !language.is_empty()) {
            Some(language) => format!(
                "hljs.highlight({}, {{language: {}, ignoreIllegals: {}}}).value",
                js_string(code),
                js_string(language),
                ignore_illegals
            ),
            None => {
                let subset = language_subset
                    .map(|subset| serde_json::to_string(subset).unwrap_or_default())
                    .unwrap_or_else(|| "undefined".to_owned());
                format!("hljs.highlightAuto({}, {subset}).value", js_string(code))
            }
        };
        self.evaluator
            .eval(&source, "highlight")
            .map_err(|error| error.to_string())
    }

    fn supports_language(&self, name: &str) -> bool {
        self.evaluator
            .eval(
                &format!("hljs.getLanguage({}) !== undefined", js_string(name)),
                "supports",
            )
            .is_ok_and(|answer| answer == "true")
    }

    fn language_count(&self) -> usize {
        self.evaluator
            .eval("hljs.listLanguages().length", "count")
            .ok()
            .and_then(|count| count.parse().ok())
            .unwrap_or(0)
    }
}
