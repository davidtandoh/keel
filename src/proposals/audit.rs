//! The approval event issues the grant. The apply event consumes it permanently.
use super::{
    CONFIG_BYTES, Key, Proposal, RECORD_BYTES, Store, canonical, cli, config, digest,
    existing_record, exists, fingerprint, input, label, managed_fs, parse, read, read_bytes,
    sha256,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

const AUDIT_BYTES: usize = 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Binding {
    owner: String,
    decision: u64,
    key: Key,
    proposal_sha256: String,
    target: String,
}

impl Binding {
    fn valid(&self) -> bool {
        label(&self.owner)
            && self.decision > 0
            && self.key.valid()
            && digest(&self.proposal_sha256)
            && digest(&self.target)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Grant {
    #[serde(flatten)]
    binding: Binding,
    prior: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
enum Action {
    Reject,
    Approve,
    RefusePrior,
    RefuseToken,
    Apply,
    Rollback,
}

#[derive(Serialize, Deserialize)]
struct Event {
    action: Action,
    config_sha256: String,
    prior: String,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    binding: Option<Binding>,
}

struct Audit {
    path: PathBuf,
    bytes: usize,
    events: Vec<Event>,
}

impl Audit {
    fn open(store: &Store) -> Result<Self> {
        let path = store.dir.join("audit.jsonl");
        let text = if exists(&path)? {
            read(&path, AUDIT_BYTES)?
        } else {
            String::new()
        };
        ensure!(text.is_empty() || text.ends_with('\n'), "incomplete audit");
        let mut events = Vec::new();
        for line in text.lines() {
            let event: Event = parse(line)?;
            ensure!(
                digest(&event.prior)
                    && digest(&event.config_sha256)
                    && match &event.binding {
                        Some(b) => b.valid(),
                        None => event.action == Action::RefuseToken,
                    },
                "invalid audit"
            );
            events.push(event);
        }
        Ok(Self {
            path,
            bytes: text.len(),
            events,
        })
    }

    /// Reserve space and open the append handle before touching a target.
    fn prepare(&self, event: &Event) -> Result<(File, Vec<u8>)> {
        let mut bytes = canonical(event)?;
        bytes.push(b'\n');
        ensure!(self.bytes + bytes.len() <= AUDIT_BYTES, "audit full");
        let file = input::open_regular(
            &self.path,
            OpenOptions::new().create(true).append(true).mode(0o600),
            true,
        )?;
        ensure!(file.metadata()?.len() == self.bytes as u64, "audit changed");
        Ok((file, bytes))
    }

    fn append(&self, event: &Event) -> Result<()> {
        let (file, bytes) = self.prepare(event)?;
        append(file, &bytes)
    }

    fn approved(&self, grant: &Grant) -> bool {
        self.events.iter().any(|e| {
            e.action == Action::Approve
                && e.prior == grant.prior
                && e.config_sha256 == grant.prior
                && e.binding.as_ref() == Some(&grant.binding)
        })
    }

    fn last_transition(&self, grant: &Grant) -> Option<Action> {
        self.events
            .iter()
            .rev()
            .find(|e| {
                e.binding.as_ref() == Some(&grant.binding)
                    && matches!(e.action, Action::Apply | Action::Rollback)
            })
            .map(|e| e.action)
    }
}

fn append(mut file: File, bytes: &[u8]) -> Result<()> {
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn decide(args: &cli::Decide, approve: bool) -> Result<Value> {
    let store = Store::open(&args.review.location)?;
    let text = read(&store.record(&args.review.id)?, RECORD_BYTES)?;
    let proposal = Proposal::from_record(&text, &args.review.id)?;
    let audit = Audit::open(&store)?;
    ensure!(
        label(&args.owner) && args.decision > 0,
        "invalid owner or decision"
    );
    ensure!(
        !audit
            .events
            .iter()
            .any(|e| matches!(e.action, Action::Approve | Action::Reject)
                && e.binding
                    .as_ref()
                    .is_some_and(|b| b.decision == args.decision)),
        "decision already recorded"
    );
    let observed = sha256(read(&store.config, CONFIG_BYTES)?.as_bytes());
    ensure!(observed == proposal.key.baseline_sha256, "prior mismatch");
    let grant = Grant {
        binding: Binding {
            owner: args.owner.clone(),
            decision: args.decision,
            key: proposal.key,
            proposal_sha256: sha256(text.as_bytes()),
            target: fingerprint(&proposal.change.target)?,
        },
        prior: observed.clone(),
    };
    let action = if approve {
        Action::Approve
    } else {
        Action::Reject
    };
    if args.write.apply {
        audit.append(&Event {
            action,
            config_sha256: observed.clone(),
            prior: observed.clone(),
            binding: Some(grant.binding.clone()),
        })?;
    }
    let status = match (args.write.apply, approve) {
        (false, _) => "preview",
        (true, true) => "approved",
        (true, false) => "rejected",
    };
    let mut receipt =
        json!({"status":status,"action":action,"config_sha256":observed,"decision":args.decision});
    if approve {
        receipt["grant"] = serde_json::to_value(grant)?;
    }
    Ok(receipt)
}

fn refuse(
    audit: &Audit,
    write: bool,
    action: Action,
    observed: &str,
    grant: Option<&Grant>,
) -> Result<Value> {
    let status = if action == Action::RefusePrior {
        "prior mismatch"
    } else {
        "invalid or consumed"
    };
    if write {
        audit.append(&Event {
            action,
            config_sha256: observed.into(),
            prior: observed.into(),
            binding: grant.map(|g| g.binding.clone()),
        })?;
    }
    Ok(json!({"status":status,"config_sha256":observed}))
}

#[derive(Deserialize)]
struct Receipt {
    grant: Grant,
}

pub(super) fn transition(args: &cli::Transition, rollback: bool) -> Result<Value> {
    let store = Store::open(&args.location)?;
    let audit = Audit::open(&store)?;
    let current = read_bytes(&store.config, CONFIG_BYTES)?;
    let observed = sha256(&current);
    let receipt = read_bytes(&args.grant, CONFIG_BYTES)?;
    if exists(&audit.path)? {
        ensure!(
            args.grant.canonicalize()? != audit.path.canonicalize()?,
            "grant aliases audit"
        );
    }
    let deny = |action, grant| refuse(&audit, args.write.apply, action, &observed, grant);
    let Some(Receipt { grant }) = std::str::from_utf8(&receipt)
        .ok()
        .and_then(|s| parse::<Receipt>(s).ok())
    else {
        return deny(Action::RefuseToken, None);
    };
    if !grant.binding.valid() || !digest(&grant.prior) {
        return deny(Action::RefuseToken, None);
    }
    let id = fingerprint(&grant.binding.key)?;
    let path = store.record(&id)?;
    // Reject unsafe files before even recording a refusal.
    let record = existing_record(&path)?;
    let expected_current = if rollback {
        &grant.binding.target
    } else {
        &grant.prior
    };
    if grant.prior != grant.binding.key.baseline_sha256 || observed != *expected_current {
        return deny(Action::RefusePrior, Some(&grant));
    }
    let matches_state = if rollback { Some(Action::Apply) } else { None };
    if !audit.approved(&grant) || audit.last_transition(&grant) != matches_state {
        return deny(Action::RefuseToken, Some(&grant));
    }
    let Some(bytes) =
        record.filter(|s| s.len() <= RECORD_BYTES && sha256(s) == grant.binding.proposal_sha256)
    else {
        return deny(Action::RefuseToken, Some(&grant));
    };
    let proposal = Proposal::from_record(std::str::from_utf8(&bytes)?, &id)?;
    if fingerprint(&proposal.change.target)? != grant.binding.target {
        return deny(Action::RefuseToken, Some(&grant));
    }
    let (action, next) = if rollback {
        (Action::Rollback, config(&proposal.prior)?)
    } else {
        (Action::Apply, config(&proposal.change.target)?)
    };
    let next_hash = sha256(&next);
    if args.write.apply {
        let event = Event {
            action,
            config_sha256: next_hash.clone(),
            prior: observed.clone(),
            binding: Some(grant.binding),
        };
        let (file, bytes) = audit.prepare(&event)?;
        let permissions = managed_fs::regular_file(&store.config)?
            .context("missing config")?
            .permissions();
        managed_fs::atomic_write(&store.config, &next, Some(permissions.clone()))?;
        if let Err(error) = append(file, &bytes) {
            // Ordinary I/O failure in the isolated process. An incomplete line
            // also prevents subsequent use. Crash recovery is outside Spec 19.
            managed_fs::atomic_write(&store.config, &current, Some(permissions))?;
            return Err(error.context("could not record transition"));
        }
    }
    let status = match (args.write.apply, rollback) {
        (false, _) => "preview",
        (true, true) => "rolled back",
        (true, false) => "applied",
    };
    Ok(
        json!({"status":status,"action":action,"prior":observed,"target":next_hash,
        "config_sha256":if args.write.apply {&next_hash} else {&observed}}),
    )
}

pub(super) fn status(args: &cli::Review) -> Result<Value> {
    let store = Store::open(&args.location)?;
    let proposal = Proposal::from_record(&read(&store.record(&args.id)?, RECORD_BYTES)?, &args.id)?;
    let observed = sha256(read(&store.config, CONFIG_BYTES)?.as_bytes());
    let audit = Audit::open(&store)?;
    let history: Vec<_> = audit
        .events
        .into_iter()
        .filter(|event| {
            event
                .binding
                .as_ref()
                .is_some_and(|b| b.key == proposal.key)
        })
        .collect();
    let consumed: Vec<_> = history
        .iter()
        .filter(|e| e.action == Action::Apply)
        .filter_map(|e| e.binding.as_ref().map(|b| b.decision))
        .collect();
    Ok(
        json!({"status":"stored","consumed_decisions":consumed,"id":args.id,"config_sha256":observed,"proposal":proposal,"history":history}),
    )
}
