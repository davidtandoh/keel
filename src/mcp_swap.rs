use serde_json::{Value, json};

pub(super) fn report() -> Value {
    #[cfg(target_os = "linux")]
    {
        read(
            std::path::Path::new("/proc"),
            std::path::Path::new("/sys/fs/cgroup"),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        json!({"status":"unsupported", "scope":"local", "source":"linux_cgroup_v2"})
    }
}

pub(super) fn configured_report(config: &std::path::Path, id: &str) -> Value {
    let unavailable =
        || json!({"status":"unavailable","scope":"configured_host","source":"linux_cgroup_v2"});
    let Ok(fleet) = keel::schema::load(config) else {
        return unavailable();
    };
    let Some(host) = fleet.hosts.get(id) else {
        return unavailable();
    };
    let mut evidence = match &host.connection {
        keel::schema::Connection::Local {} => report(),
        keel::schema::Connection::Ssh { identity } => {
            let Ok(bytes) = crate::process::Target::ssh(identity).shell(
                "exec python3 -I -B -c \"$1\"",
                &[include_str!("mcp_swap_remote.py")],
                8,
            ) else {
                return unavailable();
            };
            let Ok(value) = serde_json::from_slice(&bytes) else {
                return unavailable();
            };
            project(&value)
        }
    };
    evidence["scope"] = json!("configured_host");
    evidence
}

fn project(value: &Value) -> Value {
    const STATUSES: &[&str] = &["sampled", "partial", "unsupported", "unavailable"];
    const CATEGORIES: &[&str] = &[
        "user_workloads",
        "system_services",
        "system_init",
        "machines",
        "other",
        "service",
        "scope",
        "slice",
    ];
    let status = value["status"]
        .as_str()
        .filter(|s| STATUSES.contains(s))
        .unwrap_or("unavailable");
    let mut out = json!({"status":status,"source":"linux_cgroup_v2",
        "interpretation":"Charges are not ownership or estimated cleanup savings. Nested rows are included in parents; IDs are valid only for this sample."});
    for field in [
        "snapshot_epoch_s",
        "collection_ms",
        "swap_used_bytes",
        "swap_total_bytes",
        "ram_available_bytes",
        "charged_to_readable_top_level_bytes",
        "not_attributed_to_sampled_top_level_bytes",
        "unavailable_entries",
        "omitted_rows",
    ] {
        out[field] = json!(value[field].as_u64());
    }
    for field in ["pressure_some_avg10_percent", "pressure_full_avg10_percent"] {
        out[field] = json!(value[field].as_f64().filter(|x| (0.0..=100.0).contains(x)));
    }
    for field in ["truncated", "non_atomic_counters_mismatch"] {
        out[field] = json!(value[field].as_bool());
    }
    for (field, limit) in [("top_level", 24), ("nested_non_additive", 48)] {
        let rows: Vec<_> = value[field].as_array().into_iter().flatten().take(limit).filter_map(|row| {
            let id = row["snapshot_id"].as_u64()?;
            let parent = row["parent_snapshot_id"].as_u64();
            let bytes = row["charged_swap_bytes"].as_u64()?;
            let category = row["category"].as_str().filter(|x| CATEGORIES.contains(x)).unwrap_or("other");
            (parent.is_some() == (field == "nested_non_additive")).then(||
                json!({"snapshot_id":id,"parent_snapshot_id":parent,"category":category,"charged_swap_bytes":bytes}))
        }).collect();
        out[field] = json!(rows);
    }
    out
}

#[cfg(any(target_os = "linux", test))]
fn read(proc: &std::path::Path, root: &std::path::Path) -> Value {
    use std::{
        fs,
        io::{BufRead, BufReader, Read},
        time::{Duration, Instant},
    };
    let start = Instant::now();
    let cap = |p: &std::path::Path, n| {
        let mut data = String::new();
        fs::File::open(p)
            .ok()?
            .take(n)
            .read_to_string(&mut data)
            .ok()?;
        (data.len() < n as usize).then_some(data)
    };
    let Some(m) = cap(&proc.join("meminfo"), 8192) else {
        return json!({"status":"unavailable","scope":"local","source":"linux_cgroup_v2"});
    };
    let mem = |key: &str| {
        m.lines().find_map(|row| {
            let mut tokens = row.strip_prefix(key)?.split_ascii_whitespace();
            let val: u64 = tokens.next()?.parse().ok()?;
            (tokens.next() == Some("kB") && tokens.next().is_none())
                .then(|| val.checked_mul(1024))
                .flatten()
        })
    };
    let using = mem("SwapTotal:")
        .zip(mem("SwapFree:"))
        .and_then(|(t, f)| t.checked_sub(f));
    let psi = cap(&proc.join("pressure/memory"), 2048);
    let pressure = |kind| {
        psi.as_deref()?.lines().find_map(|line| {
            let mut items = line.split_ascii_whitespace();
            if items.next()? != kind {
                return None;
            }
            let val: f64 = items.find_map(|x| x.strip_prefix("avg10="))?.parse().ok()?;
            (0.0..=100.0).contains(&val).then_some(val)
        })
    };
    if !root.join("cgroup.controllers").is_file() {
        return json!({"status":"unsupported","scope":"local","source":"linux_cgroup_v2",
            "swap_used_bytes":using, "pressure_some_avg10_percent":pressure("some")});
    }
    let swap = |root: &std::path::Path| {
        let p = root.join("memory.swap.current");
        if !fs::symlink_metadata(&p).ok()?.is_file() {
            return None;
        }
        let mut line = String::new();
        BufReader::new(fs::File::open(p).ok()?)
            .take(64)
            .read_line(&mut line)
            .ok()?;
        if !line.ends_with('\n') {
            return None;
        }
        line.trim().parse::<u64>().ok()
    };
    let mut scanned = 0;
    let mut unavailable = 0;
    let mut truncated = false;
    let mut total = Some(0u64);
    let mut groups = Vec::new();
    let mut drilldowns = Vec::new();
    let categories = |name: &str| match name {
        "user.slice" => "user_workloads",
        "system.slice" => "system_services",
        "machine.slice" => "machines",
        "init.scope" => "system_init",
        _ if name.ends_with(".service") => "service",
        _ if name.ends_with(".scope") => "scope",
        _ if name.ends_with(".slice") => "slice",
        _ => "other",
    };
    let mut pending = vec![(root.to_owned(), None, 0)];
    let mut next_id = 0u32;
    while let Some((parent, parent_id, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&parent) else {
            unavailable += 1;
            continue;
        };
        for item in entries {
            scanned += 1;
            if scanned > 2048 || start.elapsed() > Duration::from_millis(200) {
                truncated = true;
                break;
            }
            let Ok(entry) = item else {
                unavailable += 1;
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                unavailable += 1;
                continue;
            };
            if !kind.is_dir() {
                continue;
            }
            let p = entry.path();
            let Some(bytes) = swap(&p) else {
                unavailable += 1;
                continue;
            };
            if depth == 0 {
                total = total.and_then(|x| x.checked_add(bytes));
            }
            if bytes == 0 {
                continue;
            }
            next_id += 1;
            let id = next_id;
            let row = json!({"snapshot_id": id, "parent_snapshot_id":parent_id,
                "category":categories(entry.file_name().to_str().unwrap_or("")),
                "charged_swap_bytes":bytes});
            if depth == 0 {
                groups.push((bytes, row));
                pending.push((p, Some(id), 1));
            } else {
                drilldowns.push((bytes, row));
            }
        }
        if truncated {
            break;
        }
    }
    groups.sort_by_key(|x| std::cmp::Reverse(x.0));
    drilldowns.sort_by_key(|x| std::cmp::Reverse(x.0));
    let visible_ids: std::collections::BTreeSet<_> = groups
        .iter()
        .take(24)
        .filter_map(|(_, row)| row["snapshot_id"].as_u64())
        .collect();
    let raw_nested_len = drilldowns.len();
    drilldowns.retain(|(_, row)| {
        row["parent_snapshot_id"]
            .as_u64()
            .is_some_and(|id| visible_ids.contains(&id))
    });
    let omitted_rows =
        groups.len().saturating_sub(24) + raw_nested_len.saturating_sub(drilldowns.len().min(48));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|x| x.as_secs());
    let remainder = using
        .zip(total)
        .and_then(|(used, reported)| used.checked_sub(reported));
    let mismatch = using
        .zip(total)
        .is_some_and(|(used, reported)| used < reported);
    json!({"status":if truncated || unavailable > 0 || omitted_rows > 0 || mismatch || using.is_none() || total.is_none() {"partial"} else {"sampled"},
        "scope":"local","source":"linux_cgroup_v2", "snapshot_epoch_s": now,
        "collection_ms":start.elapsed().as_millis(), "swap_used_bytes":using,
        "swap_total_bytes":mem("SwapTotal:"), "ram_available_bytes":mem("MemAvailable:"),
        "pressure_some_avg10_percent":pressure("some"), "pressure_full_avg10_percent":pressure("full"),
        "charged_to_readable_top_level_bytes":total, "not_attributed_to_sampled_top_level_bytes":remainder,
        "non_atomic_counters_mismatch":mismatch,"unavailable_entries":unavailable,"truncated":truncated,
        "omitted_rows":omitted_rows,
        "top_level":groups.into_iter().take(24).map(|x|x.1).collect::<Vec<_>>(),
        "nested_non_additive":drilldowns.into_iter().take(48).map(|x|x.1).collect::<Vec<_>>(),
        "interpretation":"Charges are not ownership or estimated cleanup savings. Nested rows are included in parents; IDs are valid only for this sample."})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_only_safe_remote_fields() {
        let safe = project(&json!({"status":"sampled","secret":"raw-ssh-identity",
            "top_level":[{"snapshot_id":1,"category":"raw-secret-path","charged_swap_bytes":42}],
            "pressure_some_avg10_percent":101.4}));
        assert_eq!(safe["top_level"][0]["category"], "other");
        assert_eq!(safe["top_level"][0]["charged_swap_bytes"], 42);
        assert!(safe["pressure_some_avg10_percent"].is_null());
        assert!(!safe.to_string().contains("raw-"));
    }

    #[test]
    fn reports_disjoint_parents_and_hides_raw_names() {
        let home = std::env::temp_dir().join(format!("keel-swap-mcp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let make = |name: &str, data: &str| {
            let path = home.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        };
        make(
            "proc/meminfo",
            "SwapTotal: 100 kB\nSwapFree: 20 kB\nMemAvailable: 150 kB\n",
        );
        make(
            "proc/pressure/memory",
            "some avg10=0.01 avg60=0.00\nfull avg10=0.00 avg60=0.00\n",
        );
        make("cgroup/cgroup.controllers", "memory");
        make("cgroup/user.slice/memory.swap.current", "40960\n");
        make(
            "cgroup/user.slice/private-account-secret.scope/memory.swap.current",
            "20480\n",
        );
        make("cgroup/system.slice/memory.swap.current", "30720\n");
        let out = read(&home.join("proc"), &home.join("cgroup"));
        assert_eq!(out["charged_to_readable_top_level_bytes"], 71680);
        assert_eq!(out["not_attributed_to_sampled_top_level_bytes"], 10240);
        assert_eq!(out["nested_non_additive"][0]["charged_swap_bytes"], 20480);
        assert_eq!(out["pressure_some_avg10_percent"], 0.01);
        assert!(!out.to_string().contains("private-account-secret"));
        make("cgroup/system.slice/memory.swap.current", "bad\n");
        let partial = read(&home.join("proc"), &home.join("cgroup"));
        assert_eq!(partial["status"], "partial");
        assert_eq!(partial["unavailable_entries"], 1);
        std::fs::remove_dir_all(home).unwrap();
    }
}
