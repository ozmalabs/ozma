// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(target_os = "linux")]
use ozma_media_parity::playback_writer::{Acquisition, Event, Writer};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Deserialize)]
struct Fixture {
    copy: PathBuf,
    steps: Vec<Step>,
    acquisitions: Vec<Trace>,
}
#[derive(Deserialize)]
struct Trace {
    copy: PathBuf,
    steps: Vec<Operation>,
}
#[derive(Deserialize)]
struct Operation {
    now: f64,
    op: String,
    request: Value,
    result: Value,
    persisted: Value,
}
#[derive(Deserialize)]
struct Step {
    now: f64,
    request: Event,
    result: Value,
    persisted: Value,
}
fn snapshot(db: &Connection) -> rusqlite::Result<Value> {
    let rows = |sql: &str| -> rusqlite::Result<Vec<Value>> {
        let mut stmt = db.prepare(sql)?;
        let mapped = stmt.query_map([], |row| {
            let mut object = json!({});
            for (i, name) in row.as_ref().column_names().iter().enumerate() {
                object[*name] = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(n) => json!(n),
                    ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                    ValueRef::Blob(b) => {
                        json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>())
                    }
                };
            }
            Ok(object)
        })?;
        mapped.collect()
    };
    let meta = rows("SELECT * FROM playback_owner_meta")?;
    assert_eq!(meta.len(), 1);
    Ok(
        json!({"meta": meta[0], "sessions": rows("SELECT * FROM playback_owner_sessions ORDER BY generation")?}),
    )
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
#[ignore = "spawned only by the playback acquisition race"]
fn contender() -> TestResult {
    let mut db = Connection::open_with_flags(
        "contenders.sqlite",
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    println!("\nready");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let request: Acquisition = serde_json::from_str(&line)?;
    let result = Writer::new(10.0, 4)
        .unwrap()
        .acquire(&mut db, &request, 202.0)?;
    if result.get("generation").is_some() {
        assert_eq!(result["generation"], 2);
        println!("acquired");
    } else {
        assert_eq!(result["status"], 409);
        println!("conflict");
    }
    Ok(())
}

fn process_race(trace: &Trace) -> TestResult {
    let root = trace.copy.parent().unwrap();
    let path = root.join("contenders.sqlite");
    let original = Connection::open_with_flags(&trace.copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    original.execute("VACUUM INTO ?", [path.to_str().unwrap()])?;
    drop(original);
    let mut children = Vec::new();
    for _ in 0..8 {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--ignored", "--exact", "contender", "--nocapture"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap() == "ready"));
        children.push((child, lines));
    }
    let request = &trace
        .steps
        .iter()
        .find(|step| step.op == "race")
        .unwrap()
        .request;
    for (child, _) in &mut children {
        writeln!(child.stdin.take().unwrap(), "{request}")?;
    }
    let mut wins = 0;
    let mut conflicts = 0;
    for (mut child, lines) in children {
        for line in lines {
            match line?.as_str() {
                "acquired" => wins += 1,
                "conflict" => conflicts += 1,
                _ => (),
            }
        }
        assert!(child.wait()?.success());
    }
    assert_eq!((wins, conflicts), (1, 7));
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let rows = snapshot(&db)?;
    assert_eq!(rows["meta"]["generation"], 2);
    assert_eq!(rows["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(rows["sessions"][1]["owner_id"], "second");
    Ok(())
}

fn race(
    trace: &Trace,
    writer: &Writer,
    request: &Acquisition,
    now: f64,
) -> rusqlite::Result<Value> {
    const WORKERS: usize = 8;
    let gate = std::sync::Barrier::new(WORKERS);
    let mut connections = (0..WORKERS)
        .map(|_| Connection::open_with_flags(&trace.copy, OpenFlags::SQLITE_OPEN_READ_WRITE))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let results = std::thread::scope(|scope| {
        let workers = connections
            .iter_mut()
            .map(|db| {
                scope.spawn(|| {
                    gate.wait();
                    writer.acquire(db, request, now)
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<rusqlite::Result<Vec<_>>>()
    })?;
    let mut winners = Vec::new();
    for result in results {
        if result.get("generation").is_some() {
            winners.push(result);
        } else {
            assert_eq!(
                result,
                json!({"status":409,"message":"Playback owner already has an active writer"})
            );
        }
    }
    assert_eq!(winners.len(), 1);
    Ok(winners.pop().unwrap())
}

fn acquisitions(trace: &Trace) -> TestResult {
    let mut writer = Writer::new(10.0, 4).unwrap();
    let mut prior = Writer::new(10.0, 4).unwrap();
    // The registries mint independent secrets. Translate only random fields;
    // generation, identity, binding, timestamps and all flags must match exactly.
    let mut leases: Vec<(&Value, Value)> = Vec::new();
    for (index, step) in trace.steps.iter().enumerate() {
        let open = || Connection::open_with_flags(&trace.copy, OpenFlags::SQLITE_OPEN_READ_WRITE);
        if step.op == "reopen" {
            let epoch = step.request.as_str().unwrap();
            writer.reopen(&mut open()?, epoch)?;
            if index == 0 {
                prior.reopen(&mut open()?, epoch)?;
            }
        } else if step.op == "stale_writer" {
            assert_eq!(step.result["status"], 503);
            let event = serde_json::from_value(step.request.clone())?;
            assert!(prior.record(&mut open()?, &event, step.now).is_err());
        } else if step.op == "event" {
            let mut event: Event = serde_json::from_value(step.request.clone())?;
            let mut expected = step.result.clone();
            if let Some((_, rust)) = leases
                .iter()
                .find(|(python, _)| python["session_id"] == event.session_id)
            {
                event.session_id = rust["session_id"].as_str().unwrap().to_owned();
                event.lease_token = rust["lease_token"].as_str().unwrap().to_owned();
                if expected.get("session_id").is_some() {
                    expected["session_id"] = rust["session_id"].clone();
                }
            }
            assert_eq!(writer.record(&mut open()?, &event, step.now)?, expected);
        } else {
            let request = serde_json::from_value(step.request.clone())?;
            let result = match step.op.as_str() {
                "race" => race(trace, &writer, &request, step.now)?,
                "open" => writer.acquire(&mut open()?, &request, step.now)?,
                _ => panic!("unknown operation"),
            };
            if step.result.get("status").is_some() {
                assert!(result == step.result, "unexpected acquisition at {index}");
            } else {
                assert_eq!(result["generation"], step.result["generation"]);
                assert_eq!(result["session_id"].as_str().unwrap().len(), 32);
                assert_eq!(result["lease_token"].as_str().unwrap().len(), 43);
                assert!(leases
                    .iter()
                    .all(|(_, old)| old["session_id"] != result["session_id"]
                        && old["lease_token"] != result["lease_token"]));
                leases.push((&step.result, result));
            }
        }
        let mut expected = step.persisted.clone();
        for row in expected["sessions"].as_array_mut().unwrap() {
            if let Some((_, rust)) = leases
                .iter()
                .find(|(python, _)| python["session_id"] == row["session_id"])
            {
                row["session_id"] = rust["session_id"].clone();
                let token = rust["lease_token"].as_str().unwrap();
                row["token_digest"] = json!(format!("{:x}", Sha256::digest(token.as_bytes())));
            }
        }
        let db = Connection::open_with_flags(&trace.copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert!(snapshot(&db)? == expected, "acquisition snapshot {index}");
    }
    Ok(())
}

#[derive(Deserialize)]
struct Reboot {
    trace: Trace,
    faults: Vec<Fault>,
    locked: PathBuf,
    epoch: String,
    event: Event,
    acquisition: Acquisition,
}

#[derive(Deserialize)]
struct Fault {
    name: String,
    copy: PathBuf,
    before: Value,
}

#[test]
fn reboot_and_registry_faults() -> TestResult {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "scripts/playback_write_fixture.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.as_mut().unwrap().write_all(b"reboot\n")?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
    let data: Reboot = serde_json::from_str(&line)?;
    assert_eq!(data.trace.steps.len(), 9);
    acquisitions(&data.trace)?;
    assert_eq!(data.faults.len(), 11);
    let mut writer = Writer::new(10.0, 4).unwrap();
    for fault in &data.faults {
        let open = || Connection::open_with_flags(&fault.copy, OpenFlags::SQLITE_OPEN_READ_WRITE);
        assert!(
            writer.reopen(&mut open()?, &data.epoch).is_err(),
            "{}",
            fault.name
        );
        assert!(
            snapshot(&open()?)? == fault.before,
            "reopen: {}",
            fault.name
        );
        assert!(
            writer
                .acquire(&mut open()?, &data.acquisition, 1000.0)
                .is_err(),
            "{}",
            fault.name
        );
        assert!(
            snapshot(&open()?)? == fault.before,
            "acquire: {}",
            fault.name
        );
        assert!(
            writer.record(&mut open()?, &data.event, 900.0).is_err(),
            "{}",
            fault.name
        );
        assert!(snapshot(&open()?)? == fault.before, "event: {}", fault.name);
    }

    // In rollback-journal mode an existing reader lets BEGIN IMMEDIATE and
    // both UPDATEs run but prevents the exclusive lock required for commit.
    let open = || Connection::open_with_flags(&data.locked, OpenFlags::SQLITE_OPEN_READ_WRITE);
    {
        let mut db = open()?;
        db.pragma_update(None, "journal_mode", "DELETE")?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        let before = snapshot(&db)?;
        assert!(writer.reopen(&mut db, "invalid").is_err());
        let reader = open()?;
        reader.execute_batch("BEGIN")?;
        assert!(snapshot(&reader)? == before);
        let changes = db.total_changes();
        let err = writer.reopen(&mut db, &data.epoch).unwrap_err();
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert_eq!(db.total_changes() - changes, 3);
        assert!(db.is_autocommit());
        drop(reader);
        assert!(snapshot(&open()?)? == before);
        writer.reopen(&mut db, &data.epoch)?;
        let after = snapshot(&open()?)?;
        assert_eq!(after["meta"]["boot_epoch"], data.epoch);
        assert!(after["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["expired"] == 1 && s["active"] == 0));
    }
    assert!(child.wait()?.success());
    assert!(!data.locked.exists());
    Ok(())
}

#[test]
fn playback_write() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = Command::new("python3")
        .args(["-I", "-B", "scripts/playback_write_fixture.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.as_mut().unwrap().write_all(b"fixture\n")?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
    let fixture: Fixture = serde_json::from_str(&line)?;
    assert_eq!(fixture.steps.len(), 38);
    let deadline = |db: &Connection, event: &Event| -> rusqlite::Result<f64> {
        db.query_row(
            "SELECT expires_at FROM playback_owner_sessions WHERE session_id=?",
            [&event.session_id],
            |row| row.get(0),
        )
    };
    let mut renewals = 0;
    for (i, step) in fixture.steps.iter().enumerate() {
        let mut db = Connection::open_with_flags(&fixture.copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let heartbeat = step.request.event == "heartbeat";
        let before = heartbeat
            .then(|| deadline(&db, &step.request))
            .transpose()?;
        let result = Writer::new(10.0, 7)
            .unwrap()
            .record(&mut db, &step.request, step.now)?;
        drop(db);
        let reopened =
            Connection::open_with_flags(&fixture.copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(result, step.result, "result at step {i}");
        if let Some(old) = before {
            let expected = if result.get("status").is_some() {
                old
            } else {
                renewals += 1;
                assert_eq!(result["position_ms"], 350);
                assert_eq!(result["state"], "playing");
                step.now + 10.0
            };
            assert_eq!(
                deadline(&reopened, &step.request)?,
                expected,
                "heartbeat deadline at step {i}"
            );
        }
        // Never dump stored token digests in assertion output.
        assert!(
            snapshot(&reopened)? == step.persisted,
            "persisted state at step {i}"
        );
    }
    assert_eq!(renewals, 1);
    assert_eq!(fixture.acquisitions.len(), 2);
    assert_eq!(fixture.acquisitions[0].steps.len(), 15);
    assert_eq!(fixture.acquisitions[1].steps.len(), 3);
    process_race(&fixture.acquisitions[0])?;
    for trace in &fixture.acquisitions {
        acquisitions(trace)?;
    }
    // A structurally valid but unmarked database must remain untouched.
    {
        let mut db = Connection::open_with_flags(&fixture.copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.pragma_update(None, "application_id", 0)?;
        let before = snapshot(&db)?;
        let writer = Writer::new(10.0, 4).unwrap();
        let request = serde_json::from_value(fixture.acquisitions[0].steps[0].request.clone())?;
        assert!(writer.acquire(&mut db, &request, 300.0).is_err());
        assert!(writer
            .record(&mut db, &fixture.steps[0].request, 300.0)
            .is_err());
        assert!(snapshot(&db)? == before);
    }
    child.stdin.as_mut().unwrap().write_all(b"verify\n")?;
    assert!(child.wait()?.success()); // wait closes stdin, releasing the temp directory
    assert!(!fixture.copy.exists());
    Ok(())
}
