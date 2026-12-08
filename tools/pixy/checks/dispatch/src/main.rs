use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use pixy_dispatch_check::{
    EXECUTABLE_RULE, FileHit, NAME_RULE, PROMPT_CLOCK_RULE, RPC_QUESTION_CLOCK_RULE,
    RPC_QUESTION_ID_RULE, RULE, SERVE_CLOCK_RULE, SERVE_SESSION_ID_RULE, SESSION_CLOCK_RULE,
    SESSION_ID_RULE, scan,
};
use serde_json::{Value, json};

const BASELINE: &str = "tools/pixy/checks/dispatch-baseline.json";
const ALLOW: &str = "tools/pixy/checks/allow.json";

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Key {
    rule: String,
    path: String,
    symbol: String,
    syntax: String,
}

impl Key {
    fn from_hit(hit: &FileHit) -> Self {
        Self {
            rule: hit.hit.rule.into(),
            path: hit.path.clone(),
            symbol: hit.hit.symbol.clone(),
            syntax: hit.hit.syntax.clone(),
        }
    }

    fn entry(&self, count: usize) -> Value {
        json!({
            "rule": self.rule,
            "path": self.path,
            "symbol": self.symbol,
            "syntax": self.syntax,
            "count": count,
        })
    }

    fn issue(&self, line: usize, problem: &str, count: usize) -> Value {
        let mut value = self.entry(count);
        value["line"] = json!(line);
        value["problem"] = json!(problem);
        value
    }
}

type Counts = BTreeMap<Key, usize>;
type Observed = BTreeMap<Key, Vec<usize>>;
type Allow = BTreeSet<(&'static str, String)>;

fn read_baseline() -> Result<Counts, Box<dyn Error>> {
    let data: Vec<Value> = serde_json::from_slice(&fs::read(BASELINE)?)?;
    let mut counts = Counts::new();
    for (index, entry) in data.into_iter().enumerate() {
        let invalid = || format!("{BASELINE}: invalid entry {}", index + 1);
        let get = |name: &str| entry[name].as_str().map(str::to_owned).ok_or_else(invalid);
        let key = Key {
            rule: get("rule")?,
            path: get("path")?,
            symbol: get("symbol")?,
            syntax: get("syntax")?,
        };
        let count = entry["count"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .filter(|&count| count > 0)
            .ok_or_else(invalid)?;
        if counts.insert(key, count).is_some() {
            return Err(format!("{BASELINE}: duplicate entry {}", index + 1).into());
        }
    }
    Ok(counts)
}

fn baseline_text(counts: &Counts) -> String {
    if counts.is_empty() {
        return "[]\n".to_owned();
    }
    let entries = counts
        .iter()
        .map(|(key, &count)| format!("  {}", key.entry(count)))
        .collect::<Vec<_>>();
    format!("[\n{}\n]\n", entries.join(",\n"))
}

fn observe(hits: Vec<FileHit>, allow: &Allow) -> (Observed, Vec<Value>) {
    let mut observed = Observed::new();
    let mut used = BTreeSet::new();
    let mut issues = Vec::new();
    for hit in hits {
        let replacement = match hit.hit.rule {
            EXECUTABLE_RULE => {
                Some("앱 진입점에서 주입한 SessionEnvironment::executable_path()를 사용한다")
            }
            PROMPT_CLOCK_RULE => Some(
                "SessionEnvironment::prompt_date()로 주입된 시계를 사용하고 렌더러에는 날짜 값을 전달한다",
            ),
            SESSION_CLOCK_RULE => Some(
                "SessionEnvironment::session_time() 또는 SessionStorage::session_time()으로 주입된 UTC 시계를 사용한다",
            ),
            SESSION_ID_RULE => {
                Some("SessionEnvironment::session_id()로 주입된 ID 공급자를 사용한다")
            }
            RPC_QUESTION_CLOCK_RULE => Some(
                "RPC 질문 레지스트리에 주입된 RpcQuestionSources::tokio_now 또는 RpcQuestionSources::wall_now를 사용한다",
            ),
            RPC_QUESTION_ID_RULE => {
                Some("RPC 질문 레지스트리에 주입된 RpcQuestionSources::id 공급자를 사용한다")
            }
            SERVE_CLOCK_RULE => Some("HostConfig::timing_clock으로 주입된 벽시계를 사용한다"),
            SERVE_SESSION_ID_RULE => {
                Some("HostConfig::session_id_provider로 주입된 ID 공급자를 사용한다")
            }
            _ => None,
        };
        if let Some(replacement) = replacement {
            issues.push(Key::from_hit(&hit).issue(hit.hit.line, replacement, 1));
            continue;
        }
        if let Some(file) = allow.get(&(hit.hit.rule, hit.path.clone())) {
            used.insert(file.clone());
        } else {
            observed
                .entry(Key::from_hit(&hit))
                .or_default()
                .push(hit.hit.line);
        }
    }
    for lines in observed.values_mut() {
        lines.sort_unstable();
    }
    issues.extend(allow.difference(&used).map(|(rule, path)| {
        json!({
            "rule": rule,
            "path": ALLOW,
            "symbol": "dispatch",
            "syntax": path,
            "line": 1,
            "problem": "사용되지 않는 예외 경로를 지워라",
            "count": 1,
        })
    }));
    (observed, issues)
}

fn compare(observed: &Observed, baseline: &Counts) -> Vec<Value> {
    let mut issues = Vec::new();
    for (key, lines) in observed {
        let previous = baseline.get(key).copied().unwrap_or(0);
        let problem = if key.rule == NAME_RULE {
            "모델·도구의 이름을 고정 문자열과 비교해 동작을 정한다"
        } else {
            "표시 오류를 문자열로 다시 분류한다"
        };
        for &line in lines.iter().skip(previous) {
            issues.push(key.issue(line, problem, 1));
        }
    }
    for (key, &previous) in baseline {
        let lines = observed.get(key);
        let current = lines.map_or(0, Vec::len);
        if current < previous {
            issues.push(key.issue(
                lines.and_then(|lines| lines.last()).copied().unwrap_or(1),
                "기준 목록을 줄여라 (dispatch -- prune)",
                previous - current,
            ));
        }
    }
    issues
}

fn prune(observed: &Observed, baseline: Counts) -> Counts {
    baseline
        .into_iter()
        .filter_map(|(key, previous)| {
            let current = previous.min(observed.get(&key).map_or(0, Vec::len));
            (current > 0).then_some((key, current))
        })
        .collect()
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mode = match args.as_slice() {
        [] => "check",
        [mode] if matches!(mode.as_str(), "check" | "generate" | "prune") => mode,
        _ => return Err("usage: pixy-dispatch-check [check|generate|prune]".into()),
    };
    let allow: Value = serde_json::from_slice(&fs::read(ALLOW)?)?;
    let mut allowed = Allow::new();
    for rule in [RULE, NAME_RULE] {
        let paths: BTreeSet<String> = serde_json::from_value(allow["dispatch"][rule].clone())?;
        allowed.extend(paths.into_iter().map(|path| (rule, path)));
    }
    let hits = scan(Path::new(".")).map_err(|errors| errors.join("\n"))?;
    let (observed, mut issues) = observe(hits, &allowed);
    if matches!(mode, "check") {
        issues.extend(compare(&observed, &read_baseline()?));
        serde_json::to_writer(io::stdout().lock(), &issues)?;
        println!();
        return Ok(if issues.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    if !issues.is_empty() {
        return Err(serde_json::to_string_pretty(&issues)?.into());
    }
    if matches!(mode, "generate") {
        let counts = observed
            .into_iter()
            .map(|(key, lines)| (key, lines.len()))
            .collect();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(BASELINE)
            .map_err(|error| format!("{BASELINE}: {error}"))?;
        file.write_all(baseline_text(&counts).as_bytes())?;
        println!("기준 항목 {}개 생성", counts.len());
    } else {
        let old = read_baseline()?;
        let before: usize = old.values().sum();
        let counts = prune(&observed, old);
        fs::write(BASELINE, baseline_text(&counts))?;
        println!("기준 진단 {before} → {}", counts.values().sum::<usize>());
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(symbol: &str) -> Key {
        Key {
            rule: RULE.into(),
            path: "crates/core/src/example.rs".into(),
            symbol: symbol.into(),
            syntax: "err . name == \"cancelled\"".into(),
        }
    }

    #[test]
    fn baseline_is_a_multiset_and_pruning_cannot_add_or_increase() {
        let baseline = Counts::from([(key("added"), 1), (key("reduced"), 2), (key("removed"), 1)]);
        let observed = Observed::from([
            (key("added"), vec![3, 3]),
            (key("reduced"), vec![8]),
            (key("new"), vec![10]),
        ]);
        let issues = compare(&observed, &baseline);
        assert_eq!(issues.len(), 4);
        let actual: Vec<_> = issues
            .iter()
            .map(|issue| {
                (
                    issue["symbol"].as_str().unwrap(),
                    issue["line"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            actual,
            [("added", 3), ("new", 10), ("reduced", 8), ("removed", 1)]
        );
        assert_eq!(
            prune(&observed, baseline),
            Counts::from([(key("added"), 1), (key("reduced"), 1)])
        );
    }
}
