// SPDX-License-Identifier: Apache-2.0
//! `upp golden-run`: run a suite of skill cases against several worker models and report
//! pass/fail plus evidence per model.
//!
//! For every model x case, one at a time (never in parallel: local model slots are shared),
//! a [`Worker`] produces the candidate output, the harness writes it to `candidate.json` and
//! runs the case's referee command (exit 0 = pass, stdout = JSON verdict). A model whose
//! adapter reports "unavailable" is SKIPPED, not failed.

use crate::proc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Exit code an adapter command uses for "service unavailable" (sysexits EX_TEMPFAIL).
pub const EXIT_UNAVAILABLE: i32 = 75;

#[derive(Debug, Clone, Deserialize)]
pub struct Suite {
    pub name: String,
    /// Text put before every case prompt (the tool envelope description).
    #[serde(default)]
    pub preamble: String,
    pub cases: Vec<Case>,
    pub models: Vec<String>,
    /// Named placeholders (`{NAME}`) usable in `referee.cmd` and `context_files`, with their
    /// defaults. The environment variable `GOLDEN_<NAME>` overrides a default.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    /// Reduce each worker output to its JSON object (drops `<think>` blocks, code fences and
    /// prose around it) before the referee sees it.
    #[serde(default)]
    pub extract_json: bool,
    /// Regex tested against the RAW worker output. A match means the harness (not the model)
    /// produced the answer, e.g. a framework refusal message: the case is classed
    /// `harness_invalid`, listed apart in the report and excluded from valid_rate but counted against strict_rate.
    #[serde(default)]
    pub harness_invalid_if: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Case {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub context: String,
    /// Files whose text is appended to the prompt context (paths may use `{NAME}` vars).
    #[serde(default)]
    pub context_files: Vec<String>,
    pub referee: RefereeSpec,
    /// Free-form expectations; the referee reads them from the case file.
    #[serde(default)]
    pub expect: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RefereeSpec {
    /// argv. `{candidate}` / `{case}` are replaced by the file paths; when `{candidate}`
    /// is absent the candidate path is appended. Suite `vars` are substituted at load time.
    pub cmd: Vec<String>,
}

/// One entry of the models config file.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelEntry {
    /// Exact model string as OpenUnum knows it (documentation and `GOLDEN_MODEL`).
    #[serde(default)]
    pub model: String,
    /// Shell line: prompt on stdin, candidate on stdout; exit 75 = service unavailable.
    /// Absent = adapter not written yet (the model is skipped).
    #[serde(default)]
    pub cmd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelsConfig {
    pub models: BTreeMap<String, ModelEntry>,
}

pub enum WorkerOut {
    Output(String),
    /// The service is down or has no adapter: the case is skipped.
    Unavailable(String),
    /// The worker ran and failed: the case counts as failed.
    Error(String),
}

pub trait Worker {
    fn candidate(&self, model: &str, case: &Case, prompt: &str) -> WorkerOut;
}

/// Runs a configured shell command per model.
pub struct CommandWorker {
    pub config: ModelsConfig,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

impl Worker for CommandWorker {
    fn candidate(&self, model: &str, case: &Case, prompt: &str) -> WorkerOut {
        let Some(entry) = self.config.models.get(model) else {
            return WorkerOut::Unavailable("model not in the models config".into());
        };
        let Some(cmd) = entry.cmd.as_deref().filter(|c| !c.trim().is_empty()) else {
            return WorkerOut::Unavailable(format!(
                "no adapter configured{}",
                if entry.note.is_empty() {
                    String::new()
                } else {
                    format!(": {}", entry.note)
                }
            ));
        };
        let mut env = entry.env.clone();
        env.insert("GOLDEN_MODEL".into(), entry.model.clone());
        env.insert("GOLDEN_MODEL_ID".into(), model.to_string());
        env.insert("GOLDEN_CASE".into(), case.id.clone());
        let argv = vec!["sh".to_string(), "-c".to_string(), cmd.to_string()];
        match proc::run(&argv, &self.cwd, Some(prompt), &env, self.timeout) {
            Err(e) => WorkerOut::Unavailable(e),
            Ok(o) if o.timed_out => {
                WorkerOut::Error(format!("worker timed out after {:?}", self.timeout))
            }
            Ok(o) if o.code == Some(EXIT_UNAVAILABLE) => {
                WorkerOut::Unavailable(proc::tail(o.stderr.trim(), 300))
            }
            Ok(o) if o.ok() => WorkerOut::Output(o.stdout),
            Ok(o) => WorkerOut::Error(format!(
                "adapter exit {:?}: {}",
                o.code,
                proc::tail(o.combined().trim(), 300)
            )),
        }
    }
}

/// Offline adapter: canned candidates `DIR/<model>/<case>.json`, else `DIR/<case>.json`.
pub struct FixtureWorker {
    pub dir: PathBuf,
}

impl Worker for FixtureWorker {
    fn candidate(&self, model: &str, case: &Case, _prompt: &str) -> WorkerOut {
        for p in [
            self.dir.join(model).join(format!("{}.json", case.id)),
            self.dir.join(format!("{}.json", case.id)),
        ] {
            if let Ok(s) = std::fs::read_to_string(&p) {
                return WorkerOut::Output(s);
            }
        }
        WorkerOut::Unavailable(format!("no fixture for case {}", case.id))
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub models: Vec<String>,
    pub out_dir: PathBuf,
    pub busy_check: Option<String>,
    pub busy_retries: u32,
    pub busy_sleep: Duration,
    pub referee_timeout: Duration,
    /// Run only these case ids (empty = all). An unknown id is an error.
    pub cases: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseResult {
    pub case: String,
    /// pass | fail | skipped | harness_invalid
    pub status: String,
    pub evidence: Value,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Coverage {
    pub scored: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelReport {
    pub model: String,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    /// Cases whose answer came from the harness, not the model; outside the rate denominator.
    pub harness_invalid: u32,
    /// Valid-only rate: passed / (passed + failed); null when nothing was scored. NOT the headline:
    /// it silently drops harness_invalid cases. Gate and headline use `strict_rate`.
    #[serde(rename = "valid_rate")]
    pub rate: Option<f64>,
    /// Headline: passed / (passed + failed + harness_invalid); null when nothing ran (all skipped).
    pub strict_rate: Option<f64>,
    /// `{scored, total}`: scored = passed + failed, total = scored + harness_invalid.
    pub coverage: Coverage,
    pub failures: Vec<Value>,
    /// `{case, note, output}` for each harness_invalid case.
    pub harness_invalid_cases: Vec<Value>,
    pub results: Vec<CaseResult>,
}

impl ModelReport {
    fn new(model: &str) -> Self {
        ModelReport {
            model: model.into(),
            passed: 0,
            failed: 0,
            skipped: 0,
            harness_invalid: 0,
            rate: None,
            strict_rate: None,
            coverage: Coverage {
                scored: 0,
                total: 0,
            },
            failures: vec![],
            harness_invalid_cases: vec![],
            results: vec![],
        }
    }
    fn push(&mut self, case: &str, status: &str, evidence: Value) {
        match status {
            "pass" => self.passed += 1,
            "fail" => {
                self.failed += 1;
                self.failures
                    .push(json!({"case": case, "evidence": evidence}));
            }
            "harness_invalid" => {
                self.harness_invalid += 1;
                self.harness_invalid_cases.push(json!({
                    "case": case,
                    "note": "worker output matched harness_invalid_if: the harness answered, not the model; excluded from valid_rate, counted as a miss in strict_rate",
                    "output": evidence,
                }));
            }
            _ => self.skipped += 1,
        }
        self.results.push(CaseResult {
            case: case.into(),
            status: status.into(),
            evidence,
        });
    }
    fn finish(&mut self) {
        let n = self.passed + self.failed;
        let t = n + self.harness_invalid;
        self.rate = (n > 0).then(|| f64::from(self.passed) / f64::from(n));
        self.strict_rate = (t > 0).then(|| f64::from(self.passed) / f64::from(t));
        self.coverage = Coverage {
            scored: n,
            total: t,
        };
    }
}

pub fn load_suite(path: &Path) -> Result<Suite, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut suite: Suite =
        serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?;
    resolve_vars(&mut suite, &|k| std::env::var(k).ok());
    let mut seen = std::collections::BTreeSet::new();
    for c in &suite.cases {
        if c.id.is_empty() || c.id.contains(['/', '\\']) || c.id.starts_with('.') {
            return Err(format!("bad case id {:?}", c.id));
        }
        if !seen.insert(c.id.clone()) {
            return Err(format!("duplicate case id {:?}", c.id));
        }
        if c.referee.cmd.is_empty() {
            return Err(format!("case {}: empty referee.cmd", c.id));
        }
    }
    Ok(suite)
}

/// Substitute `{NAME}` for every suite var in referee commands and context file paths.
/// `env` is asked for `GOLDEN_<NAME>` first.
pub fn resolve_vars(suite: &mut Suite, env: &dyn Fn(&str) -> Option<String>) {
    let vars: Vec<(String, String)> = suite
        .vars
        .iter()
        .map(|(k, d)| {
            let v = env(&format!("GOLDEN_{k}")).filter(|v| !v.is_empty());
            (format!("{{{k}}}"), v.unwrap_or_else(|| d.clone()))
        })
        .collect();
    let sub = |t: &str| vars.iter().fold(t.to_string(), |a, (k, v)| a.replace(k, v));
    for c in &mut suite.cases {
        c.referee.cmd = c.referee.cmd.iter().map(|a| sub(a)).collect();
        c.context_files = c.context_files.iter().map(|a| sub(a)).collect();
    }
}

/// First JSON object in a worker output: `<think>` blocks and code fences dropped, prose
/// around it ignored. Falls back to the unchanged text when no object parses.
pub fn extract_json_object(text: &str) -> String {
    let mut t = text.to_string();
    while let (Some(a), Some(b)) = (t.find("<think>"), t.find("</think>")) {
        if b < a {
            break;
        }
        t.replace_range(a..b + "</think>".len(), "");
    }
    if let (Some(a), Some(b)) = (t.find('{'), t.rfind('}')) {
        if a < b && serde_json::from_str::<Value>(&t[a..=b]).is_ok() {
            return t[a..=b].to_string();
        }
    }
    text.to_string()
}

pub fn load_models(path: &Path) -> Result<ModelsConfig, String> {
    let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))
}

/// Build the prompt a worker sees.
pub fn build_prompt(suite: &Suite, case: &Case) -> Result<String, String> {
    let mut p = String::new();
    if !suite.preamble.is_empty() {
        p.push_str(&suite.preamble);
        p.push_str("\n\n");
    }
    p.push_str(&case.prompt);
    if !case.context.is_empty() {
        p.push_str("\n\nContext:\n");
        p.push_str(&case.context);
    }
    for f in &case.context_files {
        let body = std::fs::read_to_string(f).map_err(|e| format!("context file {f}: {e}"))?;
        let name = Path::new(f)
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into());
        p.push_str(&format!("\n\n=== {name} ===\n{body}"));
    }
    p.push('\n');
    Ok(p)
}

/// Wait while the busy check exits non-zero. `Ok(())` = free; `Err` = still busy.
fn wait_free(opt: &Options, cwd: &Path) -> Result<(), String> {
    let Some(cmd) = &opt.busy_check else {
        return Ok(());
    };
    let argv = vec!["sh".to_string(), "-c".to_string(), cmd.clone()];
    for attempt in 0..=opt.busy_retries {
        match proc::run(&argv, cwd, None, &BTreeMap::new(), Duration::from_secs(120)) {
            Ok(o) if o.ok() => return Ok(()),
            _ if attempt == opt.busy_retries => break,
            _ => std::thread::sleep(opt.busy_sleep),
        }
    }
    Err(format!("busy after {} retries", opt.busy_retries))
}

fn referee_argv(case: &Case, candidate: &Path, case_file: &Path) -> Vec<String> {
    let c = candidate.display().to_string();
    let f = case_file.display().to_string();
    let mut has = false;
    let mut v: Vec<String> = case
        .referee
        .cmd
        .iter()
        .map(|a| {
            has |= a.contains("{candidate}");
            a.replace("{candidate}", &c).replace("{case}", &f)
        })
        .collect();
    if !has {
        v.push(c);
    }
    v
}

/// Run every selected model over every case, sequentially.
pub fn run_suite(
    suite: &Suite,
    suite_dir: &Path,
    worker: &dyn Worker,
    opt: &Options,
) -> Result<Vec<ModelReport>, String> {
    for id in &opt.cases {
        if !suite.cases.iter().any(|c| &c.id == id) {
            return Err(format!("--case {id}: no such case in suite {}", suite.name));
        }
    }
    let bad = suite
        .harness_invalid_if
        .as_deref()
        .map(|r| regex::Regex::new(r).map_err(|e| format!("harness_invalid_if: {e}")))
        .transpose()?;
    let mut reports = vec![];
    for model in &opt.models {
        let mut rep = ModelReport::new(model);
        let mut down: Option<String> = None;
        for case in suite
            .cases
            .iter()
            .filter(|c| opt.cases.is_empty() || opt.cases.contains(&c.id))
        {
            if let Some(why) = &down {
                rep.push(&case.id, "skipped", json!(why));
                continue;
            }
            let work = opt.out_dir.join(safe(model)).join(&case.id);
            std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
            if let Err(why) = wait_free(opt, suite_dir) {
                down = Some(why.clone());
                rep.push(&case.id, "skipped", json!(why));
                continue;
            }
            let prompt = build_prompt(suite, case)?;
            let out = worker.candidate(model, case, &prompt);
            let text = match out {
                WorkerOut::Unavailable(why) => {
                    down = Some(format!("unavailable: {why}"));
                    rep.push(&case.id, "skipped", json!(format!("unavailable: {why}")));
                    continue;
                }
                WorkerOut::Error(e) => {
                    rep.push(&case.id, "fail", json!({"worker_error": e}));
                    continue;
                }
                WorkerOut::Output(t) if bad.as_ref().is_some_and(|re| re.is_match(&t)) => {
                    rep.push(&case.id, "harness_invalid", json!(proc::head(&t, 400)));
                    continue;
                }
                WorkerOut::Output(t) if suite.extract_json => extract_json_object(&t),
                WorkerOut::Output(t) => t,
            };
            let cand = work.join("candidate.json");
            let case_file = work.join("case.json");
            std::fs::write(&cand, &text).map_err(|e| format!("{}: {e}", cand.display()))?;
            let case_json = json!({"id": case.id, "context": case.context, "expect": case.expect});
            std::fs::write(&case_file, case_json.to_string())
                .map_err(|e| format!("{}: {e}", case_file.display()))?;
            let argv = referee_argv(case, &cand, &case_file);
            match proc::run(
                &argv,
                suite_dir,
                None,
                &BTreeMap::new(),
                opt.referee_timeout,
            ) {
                Err(e) => rep.push(&case.id, "fail", json!({"referee_error": e})),
                Ok(o) => {
                    let verdict: Value = serde_json::from_str(o.stdout.trim())
                        .unwrap_or_else(|_| json!({"raw": proc::tail(o.combined().trim(), 500)}));
                    if o.ok() {
                        rep.push(&case.id, "pass", verdict);
                    } else if o.timed_out || o.code != Some(1) {
                        rep.push(
                            &case.id,
                            "fail",
                            json!({"referee_error": format!("exit {:?}", o.code), "verdict": verdict}),
                        );
                    } else {
                        rep.push(&case.id, "fail", verdict);
                    }
                }
            }
        }
        rep.finish();
        let path = opt.out_dir.join(format!("report-{}.json", safe(model)));
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&rep).unwrap_or_default(),
        )
        .map_err(|e| format!("{}: {e}", path.display()))?;
        reports.push(rep);
    }
    Ok(reports)
}

fn safe(model: &str) -> String {
    model
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Human summary table.
pub fn summary_table(suite: &str, reports: &[ModelReport], target: f64) -> String {
    let mut s = format!("golden-run: {suite} (target {:.0}%)\n", target * 100.0);
    s.push_str(
        "strict = pass/(pass+fail+harness_invalid), gates --target; valid = pass/(pass+fail)\n",
    );
    for r in reports {
        let total = r.coverage.total;
        let (strict, verdict) = match r.strict_rate {
            None => ("-".to_string(), "SKIPPED"),
            Some(x) => (
                format!("strict {}/{} ({:.2})", r.passed, total, x),
                if x >= target { "ok" } else { "BELOW TARGET" },
            ),
        };
        let valid = r.rate.map_or("-".to_string(), |x| format!("{x:.2}"));
        s.push_str(&format!(
            "{}: {}  coverage {}/{}  | valid {}  fail {} invalid {} skipped {}  {}\n",
            r.model,
            strict,
            r.coverage.scored,
            total,
            valid,
            r.failed,
            r.harness_invalid,
            r.skipped,
            verdict
        ));
        for h in &r.harness_invalid_cases {
            s.push_str(&format!(
                "    HARNESS_INVALID (counted against strict, not in valid) {}: {}\n",
                h["case"].as_str().unwrap_or("?"),
                proc::head(&h["output"].to_string(), 200)
            ));
        }
        for f in &r.failures {
            s.push_str(&format!(
                "    FAIL {}: {}\n",
                f["case"].as_str().unwrap_or("?"),
                proc::head(&f["evidence"].to_string(), 300)
            ));
        }
        if r.strict_rate.is_none() {
            if let Some(c) = r.results.first() {
                s.push_str(&format!(
                    "    {}\n",
                    proc::head(&c.evidence.to_string(), 200)
                ));
            }
        }
    }
    s
}

/// Exit status (STRICT rate): 0 = every non-skipped model reaches the target; 1 = one is below it;
/// 3 = nothing ran (every model skipped).
pub fn exit_code(reports: &[ModelReport], target: f64) -> i32 {
    let ran: Vec<_> = reports.iter().filter_map(|r| r.strict_rate).collect();
    if ran.is_empty() {
        3
    } else if ran.iter().all(|&x| x >= target) {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suite(referee: Vec<String>) -> Suite {
        Suite {
            name: "t".into(),
            preamble: "P".into(),
            models: vec!["m".into()],
            vars: BTreeMap::new(),
            extract_json: false,
            harness_invalid_if: None,
            cases: ["a", "b"]
                .iter()
                .map(|id| Case {
                    id: id.to_string(),
                    prompt: "do".into(),
                    context: "ctx".into(),
                    context_files: vec![],
                    referee: RefereeSpec {
                        cmd: referee.clone(),
                    },
                    expect: Value::Null,
                })
                .collect(),
        }
    }

    fn opts(dir: &Path, busy: Option<&str>) -> Options {
        Options {
            models: vec!["m".into()],
            out_dir: dir.to_path_buf(),
            busy_check: busy.map(String::from),
            busy_retries: 2,
            busy_sleep: Duration::from_millis(1),
            referee_timeout: Duration::from_secs(10),
            cases: vec![],
        }
    }

    // Referee: pass when the candidate file contains "good".
    fn grep_referee() -> Vec<String> {
        vec!["sh".into(), "-c".into(), "grep -q good \"$0\" && echo '{\"ok\":true}' || { echo '{\"reason\":\"no good\"}'; exit 1; }".into()]
    }

    #[test]
    fn fixture_pass_fail_skip() {
        let d = tempfile::tempdir().unwrap();
        let fx = d.path().join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        std::fs::write(fx.join("a.json"), "good").unwrap();
        std::fs::write(fx.join("b.json"), "bad").unwrap();
        let s = suite(grep_referee());
        let w = FixtureWorker { dir: fx.clone() };
        let r = run_suite(&s, d.path(), &w, &opts(&d.path().join("out"), None)).unwrap();
        assert_eq!((r[0].passed, r[0].failed, r[0].skipped), (1, 1, 0));
        assert_eq!(r[0].rate, Some(0.5));
        assert_eq!(r[0].strict_rate, Some(0.5));
        assert_eq!(r[0].failures[0]["case"], "b");
        assert_eq!(exit_code(&r, 0.9), 1);
        assert_eq!(exit_code(&r, 0.5), 0);
        assert!(d.path().join("out/report-m.json").exists());
        assert!(d.path().join("out/m/a/candidate.json").exists());

        std::fs::remove_file(fx.join("a.json")).unwrap();
        std::fs::remove_file(fx.join("b.json")).unwrap();
        let r = run_suite(&s, d.path(), &w, &opts(&d.path().join("out2"), None)).unwrap();
        assert_eq!((r[0].passed, r[0].failed, r[0].skipped), (0, 0, 2));
        assert_eq!(r[0].rate, None);
        assert_eq!(r[0].strict_rate, None);
        assert_eq!(exit_code(&r, 0.9), 3);
    }

    #[test]
    fn case_selector_and_harness_invalid() {
        let d = tempfile::tempdir().unwrap();
        let fx = d.path().join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        std::fs::write(fx.join("a.json"), "good").unwrap();
        std::fs::write(fx.join("b.json"), "wrote a tool call as text").unwrap();
        let mut s = suite(grep_referee());
        let w = FixtureWorker { dir: fx };
        let mut o = opts(&d.path().join("o1"), None);
        o.cases = vec!["b".into()];
        let r = run_suite(&s, d.path(), &w, &o).unwrap();
        assert_eq!(r[0].results.len(), 1);
        assert_eq!((r[0].passed, r[0].failed), (0, 1));
        o.cases = vec!["zz".into()];
        assert!(run_suite(&s, d.path(), &w, &o).is_err());
        s.harness_invalid_if = Some("tool call as text".into());
        let r = run_suite(&s, d.path(), &w, &opts(&d.path().join("o2"), None)).unwrap();
        assert_eq!((r[0].passed, r[0].failed, r[0].harness_invalid), (1, 0, 1));
        assert_eq!(r[0].rate, Some(1.0));
        assert_eq!(r[0].strict_rate, Some(0.5));
        assert_eq!(
            r[0].coverage,
            Coverage {
                scored: 1,
                total: 2
            }
        );
        assert_eq!(exit_code(&r, 0.9), 1);
        let t = summary_table("s", &r, 0.9);
        assert!(
            t.contains("strict 1/2 (0.50)  coverage 1/2  | valid 1.00"),
            "{t}"
        );
        assert_eq!(r[0].harness_invalid_cases[0]["case"], "b");
        assert_eq!(r[0].results[1].status, "harness_invalid");
    }

    #[test]
    fn command_adapter_unavailable_is_skipped_error_is_failed() {
        let d = tempfile::tempdir().unwrap();
        let s = suite(grep_referee());
        let mk = |cmd: &str| {
            let mut c = ModelsConfig::default();
            c.models.insert(
                "m".into(),
                ModelEntry {
                    model: "full/m".into(),
                    cmd: Some(cmd.into()),
                    ..Default::default()
                },
            );
            CommandWorker {
                config: c,
                cwd: d.path().to_path_buf(),
                timeout: Duration::from_secs(10),
            }
        };
        let r = run_suite(
            &s,
            d.path(),
            &mk("cat >/dev/null; echo down >&2; exit 75"),
            &opts(&d.path().join("o1"), None),
        )
        .unwrap();
        assert_eq!(r[0].skipped, 2);
        let r = run_suite(
            &s,
            d.path(),
            &mk("cat >/dev/null; exit 3"),
            &opts(&d.path().join("o2"), None),
        )
        .unwrap();
        assert_eq!(r[0].failed, 2);
        // prompt arrives on stdin, with preamble and context
        let r = run_suite(&s, d.path(), &mk("cat"), &opts(&d.path().join("o3"), None)).unwrap();
        assert_eq!(r[0].failed, 2);
        let got = std::fs::read_to_string(d.path().join("o3/m/a/candidate.json")).unwrap();
        assert!(got.starts_with("P\n\ndo\n\nContext:\nctx"));
        // no adapter configured -> skipped
        let mut w = mk("true");
        w.config.models.get_mut("m").unwrap().cmd = None;
        let r = run_suite(&s, d.path(), &w, &opts(&d.path().join("o4"), None)).unwrap();
        assert_eq!(r[0].skipped, 2);
    }

    #[test]
    fn busy_check_retries_then_skips() {
        let d = tempfile::tempdir().unwrap();
        let s = suite(grep_referee());
        let fx = d.path().join("fx");
        std::fs::create_dir_all(&fx).unwrap();
        std::fs::write(fx.join("a.json"), "good").unwrap();
        std::fs::write(fx.join("b.json"), "good").unwrap();
        let w = FixtureWorker { dir: fx };
        // always busy -> skipped without calling the worker
        let r = run_suite(
            &s,
            d.path(),
            &w,
            &opts(&d.path().join("o1"), Some("exit 1")),
        )
        .unwrap();
        assert_eq!(r[0].skipped, 2);
        // busy on the first two checks, free on the third
        let flag = d.path().join("n");
        let cmd = format!(
            "echo x >> {f}; [ $(wc -l < {f}) -ge 3 ]",
            f = flag.display()
        );
        let r = run_suite(&s, d.path(), &w, &opts(&d.path().join("o2"), Some(&cmd))).unwrap();
        assert_eq!(r[0].passed, 2);
    }

    #[test]
    fn suite_validation() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.json");
        std::fs::write(&p, r#"{"name":"x","models":[],"cases":[{"id":"../x","prompt":"p","referee":{"cmd":["true"]}}]}"#).unwrap();
        assert!(load_suite(&p).is_err());
    }

    #[test]
    fn vars_extract_and_context_files() {
        let d = tempfile::tempdir().unwrap();
        let doc = d.path().join("doc.md");
        std::fs::write(&doc, "SKILL TEXT").unwrap();
        let mut s = suite(vec!["node".into(), "{BASE}/ref.mjs".into()]);
        s.vars.insert("BASE".into(), "/default".into());
        s.vars.insert("DOCS".into(), d.path().display().to_string());
        s.cases[0].context_files = vec!["{DOCS}/doc.md".into()];
        let mut over = s.clone();
        resolve_vars(&mut s, &|_| None);
        assert_eq!(s.cases[0].referee.cmd[1], "/default/ref.mjs");
        resolve_vars(&mut over, &|k| {
            (k == "GOLDEN_BASE").then(|| "/x".to_string())
        });
        assert_eq!(over.cases[1].referee.cmd[1], "/x/ref.mjs");
        let p = build_prompt(&s, &s.cases[0]).unwrap();
        assert!(p.contains("=== doc.md ===\nSKILL TEXT"));
        s.cases[0].context_files = vec!["/nonexistent/f".into()];
        assert!(build_prompt(&s, &s.cases[0]).is_err());

        assert_eq!(
            extract_json_object("<think>{\"x\":0}</think>\n```json\n{\"a\":1}\n```"),
            "{\"a\":1}"
        );
        assert_eq!(extract_json_object("no json"), "no json");
    }
}
