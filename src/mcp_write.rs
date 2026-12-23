//! Offline MCP write adapter. Keep at most 128 pending records of 64 KiB each.
use anyhow::{Context, Result, bail, ensure};
use keel::{input, local_file, managed_fs};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: usize = 64 * 1024;
const MAX_PENDING: usize = 128;
const TTL: u64 = 300;
type Confirmer<'a> = dyn Fn(&str) -> Result<Value> + 'a;
type Planner<'a> = dyn Fn(&str, &Value) -> Result<Value> + 'a;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadinessSnapshot {
    pub governor_state: String,
    pub allow_background_spawns: bool,
    pub control_paused: bool,
    pub control_block_new: bool,
    pub control_revoke_l3: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}
pub struct WriteContext<'a> {
    pub state_dir: PathBuf,
    pub read_readiness: Box<dyn Fn() -> Result<ReadinessSnapshot> + 'a>,
    pub list_actions: Box<dyn Fn() -> Result<Value> + 'a>,
    pub plan_action: Box<Planner<'a>>,
    pub confirm_action: Box<Confirmer<'a>>,
    pub redact: Box<dyn Fn(&str) -> String + 'a>,
}
fn tier(id: &str) -> Result<&'static str> {
    match id {
        "component.check_pins"
        | "security.scan"
        | "fleet.sync_preview"
        | "inspect.clean_preview" => Ok("immediate"),
        "tracing.canary"
        | "retro.pin_trace"
        | "catalog.init"
        | "fleet.init"
        | "setup.method_pack"
        | "security.watchdog"
        | "experiment.propose"
        | "mcp.proposal_decide" => Ok("preview"),
        "housekeep.safe_reclaim" | "inspect.clean" | "fleet.sync" | "experiment.run" => {
            Ok("confirm")
        }
        _ => bail!("action_not_allowed"),
    }
}
fn string(v: &Value, key: &str) -> Result<String> {
    Ok(v[key].as_str().context("missing string field")?.to_owned())
}
fn reject_any_secret(text: &str) -> Result<()> {
    local_file::reject_secrets(text)?;
    let folded = text.to_ascii_lowercase();
    ensure!(
        ![
            "sk-",
            concat!("gh", "p_"),
            concat!("gh", "o_"),
            concat!("gh", "u_"),
            concat!("gh", "s_"),
            concat!("gh", "r_"),
            concat!("github", "_pat_"),
            "eyj",
            "tskey-",
            "xoxb-",
            concat!("ak", "ia"),
            "aiza",
            "bearer ",
            "password",
            "token=",
            "api-key",
            "api_key",
            "-----begin",
        ]
        .iter()
        .any(|marker| folded.contains(marker)),
        "input contains a possible secret"
    );
    Ok(())
}
fn reject_any_secret_in_value(value: &Value, depth: usize) -> Result<()> {
    ensure!(depth <= 16, "arguments too deep");
    match value {
        Value::String(text) => reject_any_secret(text),
        Value::Array(items) => {
            for item in items {
                reject_any_secret_in_value(item, depth + 1)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, item) in map {
                reject_any_secret(key)?;
                reject_any_secret_in_value(item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
fn safe(s: &str) -> Result<()> {
    reject_any_secret(s)?;
    ensure!(
        !s.is_empty()
            && !s.contains(['/', '\\'])
            && !s.contains("..")
            && !s.chars().any(char::is_control),
        "invalid text"
    );
    Ok(())
}
fn id(s: &str) -> Result<()> {
    safe(s)?;
    ensure!(
        s.len() <= 128
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "invalid id"
    );
    Ok(())
}
fn digest(v: &Value) -> Result<String> {
    Ok(keel::dispatch::sha256(&serde_json::to_vec(v)?))
}
fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn directory(state: &Path, name: &str) -> Result<(PathBuf, File)> {
    let path = managed_fs::absolute(&state.join(name))?;
    managed_fs::create_private_directory(&path)?;
    ensure!(
        std::fs::metadata(&path)?.permissions().mode() & 0o077 == 0,
        "directory must be private"
    );
    let lock = managed_fs::lock_directory(&path, false)?;
    Ok((path, lock))
}
fn read(path: &Path) -> Result<Value> {
    managed_fs::regular_file(path)?.context("record missing")?;
    let f = input::open_regular(path, OpenOptions::new().read(true), true)?;
    let bytes = input::read_bounded(f, LIMIT)?;
    ensure!(bytes.len() <= LIMIT, "record too large");
    Ok(serde_json::from_slice(&bytes)?)
}
fn write(path: &Path, v: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(v)?;
    ensure!(bytes.len() <= LIMIT, "record too large");
    managed_fs::regular_file(path)?;
    let parent = path.parent().context("record parent missing")?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let staged = parent.join(format!(".mcp-stage-{}-{stamp}", std::process::id()));
    let mut file = input::open_regular(
        &staged,
        OpenOptions::new().write(true).create_new(true).mode(0o600),
        true,
    )?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    managed_fs::regular_file(path)?;
    std::fs::rename(staged, path)?;
    Ok(())
}
fn scrub(ctx: &WriteContext<'_>, v: &Value) -> Result<Value> {
    ensure!(serde_json::to_vec(v)?.len() <= LIMIT, "output too large");
    fn walk(ctx: &WriteContext<'_>, v: &Value) -> Result<Value> {
        Ok(match v {
            Value::String(s) => {
                let s = (ctx.redact)(s);
                reject_any_secret(&s)?;
                json!(s)
            }
            Value::Array(a) => Value::Array(a.iter().map(|v| walk(ctx, v)).collect::<Result<_>>()?),
            Value::Object(m) => {
                let mut out = serde_json::Map::new();
                for (k, v) in m {
                    reject_any_secret(k)?;
                    let key = (ctx.redact)(k);
                    reject_any_secret(&key)?;
                    out.insert(key, walk(ctx, v)?);
                }
                Value::Object(out)
            }
            _ => v.clone(),
        })
    }
    walk(ctx, v)
}
fn schema(name: &str) -> Value {
    let text = |n| json!({"type":"string","minLength":1,"maxLength":n});
    let (properties, required) = match name {
        "keel_propose_decision" => (
            json!({"category":{"enum":["fleet_health","method","housekeep","security","benchmark"]},"title":text(160),"summary":text(1000),"host":text(128),"project":text(128),"action_hint":text(240),"evidence_refs":{"type":"array","maxItems":8,"items":text(1000)}}),
            json!(["category", "title", "summary"]),
        ),
        "keel_propose_method_update" => (
            json!({"kind":{"enum":["skill_retire","skill_update","rule_update","housekeep_tier2","benchmark_proposal"]},"target":text(128),"rationale":text(1000),"suite":text(128),"results_digest":text(128),"max_microdollars_per_attempt":{"type":"integer","minimum":0}}),
            json!(["kind", "target", "rationale"]),
        ),
        "keel_action_plan" => (
            json!({"action_id":text(128),"params":{"type":"object"}}),
            json!(["action_id"]),
        ),
        "keel_action_apply" => (
            json!({"plan_id":text(128),"apply":{"type":"boolean"},"confirm_digest":text(128)}),
            json!(["plan_id", "apply"]),
        ),
        _ => (json!({}), json!([])),
    };
    json!({"type":"object","additionalProperties":false,"properties":properties,"required":required})
}
pub fn tool_definitions() -> Vec<Value> {
    ["keel_propose_decision","keel_propose_method_update","keel_action_catalog","keel_action_plan","keel_action_apply"].into_iter().map(|name| json!({"name":name,"description":"Bounded oversight operation with explicit approval for apply.","inputSchema":schema(name),"annotations":{"readOnlyHint":name=="keel_action_catalog","destructiveHint":name=="keel_action_apply","idempotentHint":name=="keel_action_catalog"}})).collect()
}
pub fn handles(name: &str) -> bool {
    tool_definitions().iter().any(|v| v["name"] == name)
}
fn validate(name: &str, args: &Value) -> Result<()> {
    let s = schema(name);
    let obj = args.as_object().context("arguments must be an object")?;
    ensure!(
        serde_json::to_vec(args)?.len() <= LIMIT,
        "arguments too large"
    );
    for required in s["required"].as_array().context("schema")? {
        ensure!(
            obj.contains_key(required.as_str().context("schema")?),
            "missing argument"
        );
    }
    for (k, v) in obj {
        let p = s["properties"].get(k).context("unknown argument")?;
        if let Some(values) = p["enum"].as_array() {
            ensure!(values.contains(v), "invalid enum");
        }
        match p["type"].as_str() {
            Some("string") => {
                let t = v.as_str().context("string required")?;
                ensure!(
                    !t.is_empty()
                        && t.chars().count() as u64 <= p["maxLength"].as_u64().context("schema")?,
                    "text too long"
                );
            }
            Some("boolean") => ensure!(v.is_boolean(), "boolean required"),
            Some("integer") => ensure!(v.as_u64().is_some(), "unsigned integer required"),
            Some("object") => ensure!(v.is_object(), "object required"),
            Some("array") => {
                let a = v.as_array().context("array required")?;
                ensure!(a.len() <= 8, "too many references");
                for t in a {
                    ensure!(
                        t.as_str().is_some_and(|s| s.len() <= 1000),
                        "invalid reference"
                    );
                }
            }
            _ => (),
        }
    }
    reject_any_secret_in_value(args, 0)?;
    Ok(())
}
fn propose(ctx: &WriteContext<'_>, name: &str, args: &Value) -> Result<Value> {
    for value in args.as_object().context("arguments")?.values() {
        if let Some(s) = value.as_str() {
            safe(s)?;
        }
        if let Some(a) = value.as_array() {
            for s in a {
                safe(s.as_str().context("reference")?)?;
            }
        }
    }
    let method = name == "keel_propose_method_update";
    let mut record =
        json!({"tool":name,"arguments":args,"status":"pending_review","auto_applied":false});
    let hash = digest(&record)?;
    record["proposal_id"] = json!(hash);
    record["digest"] = json!(hash);
    let (dir, _lock) = directory(&ctx.state_dir, "mcp-proposals")?;
    let path = dir.join(format!("{hash}.json"));
    if managed_fs::regular_file(&path)?.is_some() {
        ensure!(read(&path)? == record, "conflicting record");
        let bytes = input::read_bounded(
            input::open_regular(&path, OpenOptions::new().read(true), true)?,
            LIMIT,
        )?;
        ensure!(
            bytes == serde_json::to_vec(&record)?,
            "noncanonical conflicting record"
        );
    } else {
        ensure!(
            scan_pending(&dir, |_| {})? < MAX_PENDING,
            "proposal queue is full ({MAX_PENDING} pending)"
        );
        write(&path, &record)?;
    }
    let mut out = json!({"status":"pending_review","auto_applied":false,"requires_human_approval":true,"queue":if method {"method_proposals"} else {"decisions"},"proposal_id":hash,"digest":hash});
    for key in if method {
        ["kind", "target"]
    } else {
        ["category", "title"]
    } {
        out[key] = args[key].clone();
    }
    scrub(ctx, &out)
}
// The caller holds the directory lock. Stream retained history without storing it.
fn scan_pending(dir: &Path, mut visit: impl FnMut(Value)) -> Result<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let record = read(&path)?;
        reject_any_secret_in_value(&record, 0)?;
        match record["status"].as_str() {
            Some("approved" | "dismissed") => continue,
            Some("pending_review") => {
                ensure!(
                    count < MAX_PENDING,
                    "more than {MAX_PENDING} pending proposals"
                );
                count += 1;
                visit(record);
            }
            _ => bail!("invalid proposal status"),
        }
    }
    Ok(count)
}

pub fn list_pending_proposals(state_dir: &Path) -> Result<Vec<Value>> {
    let dir = managed_fs::absolute(&state_dir.join("mcp-proposals"))?;
    if managed_fs::directory(&dir)?.is_none() {
        return Ok(Vec::new());
    }
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let mut result = Vec::new();
    scan_pending(&dir, |record| result.push(record))?;
    result.sort_unstable_by(|a, b| a["proposal_id"].as_str().cmp(&b["proposal_id"].as_str()));
    Ok(result)
}

fn pending_record(dir: &Path, proposal_id: &str) -> Result<(PathBuf, Value)> {
    ensure!(
        proposal_id.len() == 64
            && proposal_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid proposal id"
    );
    let path = dir.join(format!("{proposal_id}.json"));
    let record = read(&path)?;
    reject_any_secret_in_value(&record, 0)?;
    ensure!(record["proposal_id"] == proposal_id, "proposal id mismatch");
    ensure!(record["status"] == "pending_review", "proposal not pending");
    Ok((path, record))
}

pub fn pending_proposal(state_dir: &Path, proposal_id: &str) -> Result<Value> {
    let dir = managed_fs::absolute(&state_dir.join("mcp-proposals"))?;
    let _lock = managed_fs::lock_directory(&dir, false)?;
    let (_, record) = pending_record(&dir, proposal_id)?;
    Ok(record)
}

pub fn decide_proposal(state_dir: &Path, proposal_id: &str, approve: bool) -> Result<Value> {
    let (dir, _lock) = directory(state_dir, "mcp-proposals")?;
    let (path, mut record) = pending_record(&dir, proposal_id)?;
    record["status"] = json!(if approve { "approved" } else { "dismissed" });
    write(&path, &record)?;
    Ok(
        json!({"proposal_id":proposal_id,"status":record["status"],"auto_applied":false,"redacted":true}),
    )
}
pub fn dispatch(ctx: &WriteContext<'_>, name: &str, args: &Value) -> Result<Value> {
    ensure!(handles(name), "unknown tool");
    validate(name, args)?;
    match name {
        "keel_propose_decision" | "keel_propose_method_update" => propose(ctx, name, args),
        "keel_action_catalog" => {
            let catalog = (ctx.list_actions)()?;
            let actions = catalog
                .as_array()
                .or_else(|| catalog["actions"].as_array())
                .context("invalid catalog")?;
            ensure!(actions.len() <= 128, "catalog too large");
            let filtered: Vec<_> = actions
                .iter()
                .filter(|v| v["action_id"].as_str().is_some_and(|s| tier(s).is_ok()))
                .cloned()
                .collect();
            scrub(ctx, &json!({"actions":filtered}))
        }
        "keel_action_plan" => plan(ctx, args),
        "keel_action_apply" => apply(ctx, args),
        _ => bail!("unknown tool"),
    }
}
fn plan(ctx: &WriteContext<'_>, args: &Value) -> Result<Value> {
    let action = string(args, "action_id")?;
    let tier = tier(&action)?;
    let params = args.get("params").cloned().unwrap_or_else(|| json!({}));
    let readiness = scrub(ctx, &json!((ctx.read_readiness)()?))?;
    let preview = scrub(ctx, &(ctx.plan_action)(&action, &params)?)?;
    let plan_id = string(&preview, "plan_id")?;
    id(&plan_id)?;
    let expires = now()? + TTL;
    let hash = digest(&preview)?;
    let grant = json!({"plan_id":plan_id,"action_id":action,"tier":tier,"digest":hash,"expires_epoch_s":expires,"used":false});
    let (dir, _lock) = directory(&ctx.state_dir, "mcp-grants")?;
    let path = dir.join(format!("{plan_id}.json"));
    ensure!(
        managed_fs::regular_file(&path)?.is_none(),
        "grant already exists"
    );
    write(&path, &grant)?;
    Ok(
        json!({"dry_run":true,"applied":false,"plan_id":plan_id,"action_id":action,"tier":tier,"confirm_label":preview["confirm_label"],"readiness_gate":readiness,"expires_utc":preview["expires_utc"],"preview":preview,"digest":hash}),
    )
}
fn apply(ctx: &WriteContext<'_>, args: &Value) -> Result<Value> {
    if args["apply"] == false {
        if let Some(pid) = args.get("plan_id").and_then(Value::as_str) {
            id(pid)?;
        }
        return Ok(json!({"status":"dry_run","applied":false}));
    }
    let plan_id = string(args, "plan_id")?;
    id(&plan_id)?;
    let (dir, lock) = directory(&ctx.state_dir, "mcp-grants")?;
    let path = dir.join(format!("{plan_id}.json"));
    let mut grant = read(&path)?;
    ensure!(grant["used"] == false, "grant_already_used");
    ensure!(
        grant["expires_epoch_s"]
            .as_u64()
            .context("invalid expiry")?
            > now()?,
        "grant_expired"
    );
    if let Some(hash) = args.get("confirm_digest") {
        ensure!(hash == &grant["digest"], "digest_mismatch");
    }
    let action = string(&grant, "action_id")?;
    let tier = tier(&action)?;
    ensure!(
        grant["tier"] == tier && grant["plan_id"] == plan_id,
        "invalid grant"
    );
    let ready = (ctx.read_readiness)()?;
    ensure!(
        !ready.control_paused && !ready.control_block_new,
        "control_stop_active"
    );
    ensure!(tier != "confirm" || !ready.control_revoke_l3, "l3_revoked");
    ensure!(
        tier == "immediate" || matches!(ready.governor_state.as_str(), "GREEN" | "YELLOW"),
        "readiness_blocked"
    );
    ensure!(
        tier != "confirm" || ready.governor_state != "YELLOW" || ready.allow_background_spawns,
        "readiness_yellow_held"
    );
    grant["used"] = json!(true);
    write(&path, &grant)?;
    lock.sync_all()?;
    drop(lock);
    let receipt = scrub(ctx, &(ctx.confirm_action)(&plan_id)?)?;
    Ok(
        json!({"status":"applied","applied":true,"receipt_id":digest(&receipt)?,"plan_id":plan_id,"action_id":action,"tier":tier,"receipt":receipt,"redacted":true}),
    )
}
