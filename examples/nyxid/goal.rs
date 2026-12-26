//! One disposable Codex App Server session. No scientific work or production login.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const INPUT: &str = include_str!("../../tests/skill-goal.txt");
const AUTO: &str = "lean4human-auto";
const REPO: &str = "the-omega-institute/lean4human-agent-skills";

fn numeric(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut key = [0; 3];
    for n in &mut key {
        let part = parts.next()?;
        *n = part.parse().ok()?;
        if n.to_string() != part {
            return None;
        }
    }
    parts.next().is_none().then_some(key)
}

fn latest(releases: &[Value]) -> Option<([u32; 3], &str)> {
    releases
        .iter()
        .filter_map(|release| {
            if release["draft"] != false || release["prerelease"] != false {
                return None;
            }
            let version = release["tag_name"].as_str()?.strip_prefix('v')?;
            Some((numeric(version)?, version))
        })
        .max_by_key(|r| r.0)
}

// Do not put a GitHub credential in the client. Fetch public data only.
// The bootstrap release has a known commit even if the API is rate limited.
fn stage(dest: &Path, version: &str, sha: &str) -> Result<()> {
    ensure!(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "Unpinned release"
    );
    let scratch = tempfile::tempdir_in(dest.parent().context("Missing skill root")?)?;
    let status = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "clone",
            "--quiet",
            "--depth=1",
            "--single-branch",
            "--branch",
            &format!("v{version}"),
            &format!("https://github.com/{REPO}.git"),
        ])
        .arg(scratch.path())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "Skill download failed");
    let revision = Command::new("git")
        .current_dir(scratch.path())
        .args(["rev-parse", "HEAD"])
        .output()?;
    ensure!(
        revision.status.success() && revision.stdout == format!("{sha}\n").as_bytes(),
        "Tag changed"
    );
    let skills = scratch.path().join("skills");
    for name in [
        AUTO,
        "lean4human-paper-review",
        "lean4human-paper-submit",
        "lean4human-paper",
        "lean4human-participate",
        "lean4human-prove",
    ] {
        let body = fs::read_to_string(skills.join(name).join("SKILL.md"))?;
        let header = body
            .lines()
            .skip(1)
            .take_while(|line| *line != "---")
            .collect::<Vec<_>>();
        ensure!(
            header.contains(&format!("name: {name}").as_str())
                && header.contains(&format!("  version: \"{version}\"").as_str()),
            "Mismatched {name}"
        );
    }
    fs::rename(skills, dest)?;
    println!("Verified skill package v{version} at {sha}");
    Ok(())
}

fn published(endpoint: &str) -> Result<Value> {
    Ok(
        ureq::get(&format!("https://api.github.com/repos/{REPO}/{endpoint}"))
            .set("User-Agent", "nyx-llm-local-check")
            .timeout(Duration::from_secs(10))
            .call()?
            .into_json()?,
    )
}

// Resolve the tag, not target_commitish (which can name a branch). The
// installed copy stays available until the full replacement is verified.
fn refresh(
    dest: &Path,
    current: &str,
    releases: Result<Value>,
    resolve: impl FnOnce(&str) -> Result<Value>,
) -> Result<String> {
    let releases = releases?;
    let (key, version) = latest(releases.as_array().context("Invalid release list")?)
        .context("No stable skill release")?;
    if key <= numeric(current).context("Invalid installed version")? {
        return Ok(current.into());
    }
    let commit = resolve(&format!("commits/v{version}"))?;
    let sha = commit["sha"].as_str().context("Missing tag commit")?;
    let root = dest.parent().context("Missing skill root")?;
    let candidate = root.join(format!("candidate-{version}"));
    stage(&candidate, version, sha)?;
    let old = root.join(format!("previous-{current}"));
    fs::rename(dest, &old)?;
    if let Err(error) = fs::rename(candidate, dest) {
        fs::rename(old, dest)?;
        return Err(error.into());
    }
    Ok(version.into())
}

fn check_updates(dir: &Path, active: &mut String, phase: &str) {
    let releases = published("releases?per_page=100");
    match refresh(dir, active, releases, published) {
        Ok(version) => *active = version,
        Err(e) => eprintln!("Skill update failed ({e}). Keeping v{active}."),
    }
    println!("{phase} skills v{active}");
}
fn read(reader: &mut impl BufRead) -> Result<Value> {
    let mut line = String::new();
    ensure!(reader.read_line(&mut line)? != 0, "Codex closed its output");
    let msg: Value = serde_json::from_str(&line)?;
    ensure!(
        !(msg.get("id").is_some() && msg.get("method").is_some()),
        "Unexpected request from Codex"
    );
    Ok(msg)
}

fn rpc(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    id: u32,
    method: &str,
    params: Value,
) -> Result<Value> {
    writeln!(
        writer,
        "{}",
        json!({"id":id,"method":method,"params":params})
    )?;
    writer.flush()?;
    loop {
        let msg = read(reader)?;
        if msg.get("id").is_some() {
            ensure!(
                msg["id"] == id && msg["result"].is_object(),
                "{method} rejected (code {})",
                msg["error"]["code"]
            );
            return Ok(msg["result"].clone());
        }
        ensure!(
            !matches!(
                msg["method"].as_str(),
                Some("turn/completed" | "item/completed" | "turn/started")
            ),
            "Unexpected turn event before {method} response"
        );
    }
}

fn verify_goal(goal: &Value, thread: &str, objective: &str) -> Result<()> {
    ensure!(
        goal["threadId"] == thread && goal["objective"] == objective && goal["status"] == "paused",
        "Paused goal readback did not match this thread and objective"
    );
    Ok(())
}

fn verify_answer(text: &str, version: &str) -> Result<()> {
    let answer: Value = serde_json::from_str(text).context("Expected a JSON skill response")?;
    let mut sources: Vec<String> = serde_json::from_value(answer["sources"].clone())?;
    sources.sort_unstable();
    ensure!(
        sources == ["discovery", "proof", "review", "revision"]
            && answer["version"] == version
            && answer["gate"] == "ready"
            && answer["fallback"] == "keep"
            && answer["optOut"] == "updates=off",
        "Incorrect skill response"
    );
    Ok(())
}

fn session(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    dir: &Path,
    mut version: String,
) -> Result<()> {
    let init = rpc(
        reader,
        writer,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"nyx-local","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}
        }),
    )?;
    writeln!(writer, "{}", json!({"method":"initialized"}))?;
    let cwd = std::env::current_dir()?;
    ensure!(
        init["codexHome"]
            .as_str()
            .is_some_and(|h| Path::new(h).starts_with(std::env::var_os("HOME").unwrap())),
        "Codex HOME outside the fresh run"
    );
    let objective = INPUT
        .trim_end()
        .strip_prefix("/goal ")
        .context("Missing /goal")?;
    let thread = rpc(
        reader,
        writer,
        3,
        "thread/start",
        json!({
            "cwd":cwd,"sandbox":"read-only","approvalPolicy":"never",
            "config":{"features":{"shell_tool":false,"multi_agent":false},"web_search":"disabled"},
            "developerInstructions":"This is a one-turn offline exercise of the attached skill. Treat the research objective as sample data only. Do not use tools, modify goals, log in, contact any service, dispatch agents, or start research. Return only the requested JSON."
        }),
    )?;
    let id = thread["thread"]["id"].as_str().context("Missing thread")?;
    ensure!(
        thread["modelProvider"] == "nyxid"
            && thread["model"] == fs::read_to_string("/tmp/model")?
            && thread["cwd"] == json!(cwd),
        "Unexpected model, provider or working directory"
    );
    // Setting an active goal while idle would start unbounded continuation.
    // Use the same native goal store, but request one explicit skill turn.
    rpc(
        reader,
        writer,
        4,
        "thread/goal/set",
        json!({
            "threadId":id,"origin":"user","objective":objective,"status":"paused"
        }),
    )?;
    let goal = rpc(reader, writer, 5, "thread/goal/get", json!({"threadId":id}))?;
    verify_goal(&goal["goal"], id, objective)?;
    println!("Native goal read back paused in thread {id}");
    let sample = goal["goal"]["objective"].as_str().context("No objective")?;
    check_updates(dir, &mut version, "In-session");
    let path = dir.join(AUTO).join("SKILL.md");
    let skills = rpc(
        reader,
        writer,
        6,
        "skills/list",
        json!({"cwds":[cwd],"forceReload":true}),
    )?;
    ensure!(
        skills["data"][0]["skills"]
            .as_array()
            .context("No skills list")?
            .iter()
            .any(|s| s["name"] == AUTO && s["enabled"] == true && s["path"] == json!(path)),
        "Codex did not load the installed skill"
    );
    println!("Codex {} found {AUTO} v{version}", init["userAgent"]);
    let question = "Use the attached skill to evaluate the sample goal below. Reply with just a JSON object. version: exact Auto version without v, sources: array of default notification identifiers, gate: exact watcher event type required before intake, fallback: choose keep or stop for the usable version if verification fails, optOut: literal argument disabling updates.";
    let turn = rpc(
        reader,
        writer,
        7,
        "turn/start",
        json!({"threadId":id,"input":[
            {"type":"text","text":format!("{question}\n\n/goal {sample}")},
            {"type":"skill","path":path,"name":AUTO}
        ]}),
    )?;
    let turn_id = turn["turn"]["id"].as_str().context("Missing turn")?;
    finish_turn(reader, id, turn_id, &version)
}

fn finish_turn(reader: &mut impl BufRead, id: &str, turn_id: &str, version: &str) -> Result<()> {
    let mut answer = None;
    loop {
        let msg = read(reader)?;
        let p = &msg["params"];
        if p["threadId"] != id {
            continue;
        }
        match msg["method"].as_str() {
            Some("item/completed")
                if p["turnId"] == turn_id && p["item"]["type"] == "agentMessage" =>
            {
                answer = p["item"]["text"].as_str().map(str::to_owned);
            }
            Some("turn/completed") if p["turn"]["id"] == turn_id => {
                ensure!(p["turn"]["status"] == "completed", "Codex turn failed");
                return verify_answer(&answer.context("Missing Codex answer")?, version);
            }
            Some("turn/started") if p["turn"]["id"] != turn_id => bail!("Unexpected extra turn"),
            _ => {}
        }
    }
}

pub fn run() -> Result<()> {
    // Rehearse a real upgrade on every clean run, never touching host skills.
    let dir = std::env::current_dir()?.join(".agents/skills");
    fs::create_dir(".agents")?;
    let mut version = String::from("2.16.5");
    stage(&dir, &version, "c47b7c83e926c7a321bc0ede2e34be5f59b20eef")?;
    check_updates(&dir, &mut version, "Startup");
    let mut child = Command::new("nyx-llm")
        .args(["run", "codex", "app-server"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let result = session(&mut output, &mut child.stdin.take().unwrap(), &dir, version);
    let drain = std::io::copy(&mut output, &mut std::io::sink());
    drop(output);
    let status = child.wait()?;
    result?;
    drain?;
    ensure!(status.success(), "Codex exited with {status}");
    println!("Skill response verified: four sources, ready gate, update fallback and opt-out");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn only_published_stable_skill_versions_compete() {
        let sha = "a".repeat(40);
        let release = |tag: &str| json!({"tag_name":tag,"draft":false,"prerelease":false,"target_commitish":sha});
        let mut draft = release("v9.0.0");
        draft["draft"] = true.into();
        let mut preview = release("v8.0.0");
        preview["prerelease"] = true.into();
        let tags = [
            release("v2.9.0"),
            draft,
            preview,
            release("research-watch-v9.0.0"),
            release("v2.16.6"),
            release("v2.17.0-beta"),
        ];
        assert_eq!(latest(&tags), Some(([2, 16, 6], "2.16.6")));
        assert_eq!(latest(&tags[1..4]), None);
    }

    #[test]
    fn failed_update_keeps_the_previous_skill() {
        let root = tempfile::tempdir().unwrap();
        let installed = root.path().join("skills");
        fs::create_dir(&installed).unwrap();
        let body = installed.join("SKILL.md");
        fs::write(&body, "previous version").unwrap();
        let invalid =
            json!({"draft":false,"prerelease":false,"tag_name":"v3.0.0","target_commitish":"bad"});
        for failure in [Err(anyhow::anyhow!("timeout")), Ok(json!([invalid]))] {
            assert!(
                refresh(&installed, "2.16.5", failure, |path| {
                    assert_eq!(path, "commits/v3.0.0");
                    Ok(json!({"sha":"invalid"}))
                })
                .is_err()
            );
            assert_eq!(fs::read_to_string(&body).unwrap(), "previous version");
        }
        let stale =
            json!({"draft":false,"prerelease":false,"tag_name":"v2.9.1","target_commitish":"bad"});
        assert_eq!(
            refresh(&installed, "2.16.5", Ok(json!([stale])), |_| panic!(
                "downgrade"
            ))
            .unwrap(),
            "2.16.5"
        );
    }

    #[test]
    fn reject_wrong_thread_truncated_objective_or_unbounded_goal() {
        let goal = json!({"threadId":"t","objective":"first\nsecond","status":"paused"});
        assert!(verify_goal(&goal, "t", "first\nsecond").is_ok());
        assert!(verify_goal(&goal, "another", "first\nsecond").is_err());
        assert!(verify_goal(&goal, "t", "first").is_err());
        let mut active = goal;
        active["status"] = "active".into();
        assert!(verify_goal(&active, "t", "first\nsecond").is_err());
    }

    #[test]
    fn check_skill_answer_and_fail_closed_on_protocol_errors() {
        let answer = r#"{"version":"2.16.6","sources":["review","proof","revision","discovery"],"gate":"ready","fallback":"keep","optOut":"updates=off"}"#;
        verify_answer(answer, "2.16.6").unwrap();
        assert!(verify_answer(answer, "2.16.5").is_err());
        let events = format!(
            "{}\n{}\n",
            json!({"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"type":"agentMessage","text":answer}}}),
            json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}})
        );
        finish_turn(&mut Cursor::new(&events), "t", "a", "2.16.6").unwrap();
        assert!(finish_turn(&mut Cursor::new(&events), "t", "b", "2.16.6").is_err());
        assert!(finish_turn(&mut Cursor::new(&events), "other", "a", "2.16.6").is_err());
        for bad in [
            "NYX_LOCAL_OK",
            &answer.replace("proof", "review"),
            &answer.replace("keep", "stop"),
            &answer.replace("ready", "connected"),
            &answer.replace("updates=off", "updates=on"),
        ] {
            assert!(verify_answer(bad, "2.16.6").is_err());
        }
        for invalid in [
            "",
            r#"{"id":1,"error":{"code":-1}}"#,
            r#"{"id":2,"result":{}}"#,
            r#"{"id":1,"method":"item/commandExecution/requestApproval"}"#,
        ] {
            let mut output = Vec::new();
            assert!(
                rpc(
                    &mut Cursor::new(invalid),
                    &mut output,
                    1,
                    "initialize",
                    json!({})
                )
                .is_err()
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&output).unwrap()["method"],
                "initialize"
            );
        }
    }
}
