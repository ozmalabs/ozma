use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "pack-store-test-{}-{}-{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    exited: bool,
}

impl Session {
    fn start(cache: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pack-store"))
            .arg(cache)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pack-store");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin: Some(stdin),
            stdout,
            exited: false,
        }
    }

    fn send(&mut self, request: &Value) {
        let stdin = self.stdin.as_mut().expect("open stdin");
        writeln!(stdin, "{}", serde_json::to_string(request).unwrap()).unwrap();
        stdin.flush().unwrap();
    }

    fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("open stdin");
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).expect("read response");
        assert!(read > 0, "pack-store closed stdout early");
        serde_json::from_str(&line).unwrap_or_else(|error| {
            panic!("response is not JSON: {error}: {line:?}");
        })
    }

    fn request(&mut self, request: &Value) -> Value {
        self.send(request);
        self.recv()
    }

    fn request_raw(&mut self, line: &str) -> Value {
        self.send_raw(line);
        self.recv()
    }

    fn close(mut self) {
        self.stdin.take();
        let status = self.child.wait().expect("wait pack-store");
        self.exited = true;
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            use std::io::Read;
            let _ = pipe.read_to_string(&mut stderr);
        }
        assert!(status.success(), "pack-store exit {status}: {stderr}");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.exited {
            self.stdin.take();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spec(
    op: &str,
    app: &str,
    root: &Path,
    entry: &str,
    files: &[&str],
    recipe: &str,
    artifact: Option<&Path>,
) -> Value {
    let mut value = json!({
        "op": op,
        "app": app,
        "root": root.to_string_lossy(),
        "entry": entry,
        "files": files,
        "recipe": recipe,
    });
    if let Some(path) = artifact {
        value["artifact"] = Value::String(path.to_string_lossy().into_owned());
    }
    value
}

fn seed_app(root: &Path, app: &str, leaf_body: &str, entry_body: &str, shared: Option<&str>) {
    write_file(
        &root.join(format!("mods/{app}/hooks/register.ts")),
        entry_body.as_bytes(),
    );
    write_file(
        &root.join(format!("mods/{app}/hooks/leaf.ts")),
        leaf_body.as_bytes(),
    );
    write_file(
        &root.join(format!("mods/{app}/hooks/hooks.json")),
        br#"{"modules":["./register.ts"]}"#,
    );
    if let Some(shared) = shared {
        write_file(&root.join("mods/types/shared.ts"), shared.as_bytes());
    }
}

fn app_files(app: &str, shared: bool) -> Vec<String> {
    let mut files = vec![
        format!("mods/{app}/hooks/register.ts"),
        format!("mods/{app}/hooks/leaf.ts"),
        format!("mods/{app}/hooks/hooks.json"),
    ];
    if shared {
        files.push("mods/types/shared.ts".into());
    }
    files
}

#[test]
fn install_lookup_persistence_leaf_change_snapshot_reuse_and_artifact_drift() {
    let temp = TempDir::new("reuse");
    let root_a = temp.path.join("work-a");
    let root_b = temp.path.join("work-b");
    for root in [&root_a, &root_b] {
        seed_app(root, "diff", "leaf-v1\n", "entry-v1\n", None);
    }
    let artifact = temp.path.join("out/entry.js");
    write_file(&artifact, b"artifact-v1\n");
    let cache = temp.path.join("cache");
    let files = app_files("diff", false);
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let lookup = spec(
        "lookup",
        "diff",
        &root_a,
        "mods/diff/hooks/register.ts",
        &file_refs,
        "recipe-1",
        None,
    );
    let install = spec(
        "install",
        "diff",
        &root_a,
        "mods/diff/hooks/register.ts",
        &file_refs,
        "recipe-1",
        Some(&artifact),
    );

    let mut session = Session::start(&cache);
    let cold = session.request(&lookup);
    assert_eq!(cold["ok"], true);
    assert_eq!(cold["hit"], false);
    assert!(cold["path"].is_null());

    let installed = session.request(&install);
    assert_eq!(installed["ok"], true);
    assert_eq!(installed["hit"], false);
    assert_eq!(installed["installed"], true);
    let cached_path = PathBuf::from(installed["path"].as_str().expect("cached path"));
    assert!(cached_path.is_absolute());
    assert!(cached_path.starts_with(cache.canonicalize().unwrap()));
    assert_eq!(fs::read(&cached_path).unwrap(), b"artifact-v1\n");

    let repeated = session.request(&install);
    assert_eq!(repeated["ok"], true);
    assert_eq!(repeated["hit"], true);
    assert_eq!(repeated["reused"], true);
    assert_eq!(repeated["path"], installed["path"]);

    let hit_a = session.request(&lookup);
    assert_eq!(hit_a["ok"], true);
    assert_eq!(hit_a["hit"], true);
    assert_eq!(hit_a["path"], installed["path"]);

    // Same content closure at another root reuses the snapshot pack.
    let lookup_b = spec(
        "lookup",
        "diff",
        &root_b,
        "mods/diff/hooks/register.ts",
        &file_refs,
        "recipe-1",
        None,
    );
    let hit_b = session.request(&lookup_b);
    assert_eq!(hit_b["ok"], true);
    assert_eq!(hit_b["hit"], true);
    assert_eq!(hit_b["path"], installed["path"]);
    session.close();

    // Persistence across a new resident process.
    let mut restarted = Session::start(&cache);
    let persisted = restarted.request(&lookup);
    assert_eq!(persisted["hit"], true);
    assert_eq!(persisted["path"], installed["path"]);

    // A changed leaf changes the closure key and misses at root A while the
    // unchanged snapshot at root B still reuses the pinned pack.
    write_file(&root_a.join("mods/diff/hooks/leaf.ts"), b"leaf-v2\n");
    let changed = restarted.request(&lookup);
    assert_eq!(changed["ok"], true);
    assert_eq!(changed["hit"], false);
    let still_b = restarted.request(&lookup_b);
    assert_eq!(still_b["hit"], true);
    assert_eq!(still_b["path"], installed["path"]);

    // Artifact drift is detected by re-hashing the cached pack.
    write_file(&cached_path, b"artifact-vX\n");
    let drift = restarted.request(&lookup_b);
    assert_eq!(drift["ok"], true);
    assert_eq!(drift["hit"], false);
    assert_eq!(drift["reason"], "artifact_drift");

    // Reinstalling the same verified artifact repairs the pack atomically.
    let repaired = restarted.request(&spec(
        "install",
        "diff",
        &root_b,
        "mods/diff/hooks/register.ts",
        &file_refs,
        "recipe-1",
        Some(&artifact),
    ));
    assert_eq!(repaired["ok"], true);
    assert_eq!(repaired["installed"], true);
    assert_eq!(fs::read(&cached_path).unwrap(), b"artifact-v1\n");
    let recovered = restarted.request(&lookup_b);
    assert_eq!(recovered["ok"], true);
    assert_eq!(recovered["hit"], true);
    restarted.close();
}

#[test]
fn closure_invalidation_independent_apps_and_pinned_old_packs() {
    let temp = TempDir::new("closure");
    let root = temp.path.join("work");
    let old_root = temp.path.join("old-work");
    seed_app(
        &root,
        "diff",
        "diff-v1\n",
        "diff-entry\n",
        Some("shared-v1\n"),
    );
    seed_app(
        &root,
        "easel",
        "easel-v1\n",
        "easel-entry\n",
        Some("shared-v1\n"),
    );
    seed_app(
        &root,
        "telemetry",
        "telemetry-v1\n",
        "telemetry-entry\n",
        None,
    );
    // Copy the pre-change snapshot to a second root for old-pack reuse.
    for (relative, body) in [
        ("mods/types/shared.ts", "shared-v1\n"),
        ("mods/diff/hooks/register.ts", "diff-entry\n"),
        ("mods/diff/hooks/leaf.ts", "diff-v1\n"),
        (
            "mods/diff/hooks/hooks.json",
            "{\"modules\":[\"./register.ts\"]}",
        ),
    ] {
        write_file(&old_root.join(relative), body.as_bytes());
    }

    let diff_artifact_v1 = temp.path.join("out/diff-v1.js");
    let diff_artifact_v2 = temp.path.join("out/diff-v2.js");
    let easel_artifact = temp.path.join("out/easel.js");
    let telemetry_artifact = temp.path.join("out/telemetry.js");
    write_file(&diff_artifact_v1, b"diff-artifact-v1\n");
    write_file(&diff_artifact_v2, b"diff-artifact-v2\n");
    write_file(&easel_artifact, b"easel-artifact\n");
    write_file(&telemetry_artifact, b"telemetry-artifact\n");

    let diff_files = app_files("diff", true);
    let easel_files = app_files("easel", true);
    let telemetry_files = app_files("telemetry", false);
    let diff_refs: Vec<&str> = diff_files.iter().map(String::as_str).collect();
    let easel_refs: Vec<&str> = easel_files.iter().map(String::as_str).collect();
    let telemetry_refs: Vec<&str> = telemetry_files.iter().map(String::as_str).collect();

    let lookup = |app: &str, root: &Path, entry: &str, files: &[&str], recipe: &str| {
        spec("lookup", app, root, entry, files, recipe, None)
    };

    let cache = temp.path.join("cache");
    let mut session = Session::start(&cache);
    let diff_install_v1 = session.request(&spec(
        "install",
        "diff",
        &root,
        "mods/diff/hooks/register.ts",
        &diff_refs,
        "recipe-diff",
        Some(&diff_artifact_v1),
    ));
    let easel_install = session.request(&spec(
        "install",
        "easel",
        &root,
        "mods/easel/hooks/register.ts",
        &easel_refs,
        "recipe-easel",
        Some(&easel_artifact),
    ));
    let telemetry_install = session.request(&spec(
        "install",
        "telemetry",
        &root,
        "mods/telemetry/hooks/register.ts",
        &telemetry_refs,
        "recipe-telemetry",
        Some(&telemetry_artifact),
    ));
    for response in [&diff_install_v1, &easel_install, &telemetry_install] {
        assert_eq!(response["ok"], true);
        assert_eq!(response["installed"], true);
    }
    let diff_v1_path = diff_install_v1["path"].clone();
    assert_ne!(diff_v1_path, easel_install["path"]);
    assert_ne!(easel_install["path"], telemetry_install["path"]);

    // One leaf change invalidates only the diff closure.
    write_file(&root.join("mods/diff/hooks/leaf.ts"), b"diff-v2\n");
    let diff_miss = session.request(&lookup(
        "diff",
        &root,
        "mods/diff/hooks/register.ts",
        &diff_refs,
        "recipe-diff",
    ));
    assert_eq!(diff_miss["ok"], true);
    assert_eq!(diff_miss["hit"], false);
    let easel_hit = session.request(&lookup(
        "easel",
        &root,
        "mods/easel/hooks/register.ts",
        &easel_refs,
        "recipe-easel",
    ));
    assert_eq!(easel_hit["hit"], true);
    assert_eq!(easel_hit["path"], easel_install["path"]);
    let telemetry_hit = session.request(&lookup(
        "telemetry",
        &root,
        "mods/telemetry/hooks/register.ts",
        &telemetry_refs,
        "recipe-telemetry",
    ));
    assert_eq!(telemetry_hit["hit"], true);
    assert_eq!(telemetry_hit["path"], telemetry_install["path"]);

    // Installing a new diff pack is atomic and leaves independent apps and the
    // old pinned diff pack reusable.
    let diff_install_v2 = session.request(&spec(
        "install",
        "diff",
        &root,
        "mods/diff/hooks/register.ts",
        &diff_refs,
        "recipe-diff",
        Some(&diff_artifact_v2),
    ));
    assert_eq!(diff_install_v2["ok"], true);
    assert_eq!(diff_install_v2["installed"], true);
    assert_ne!(diff_install_v2["path"], diff_v1_path);
    assert_eq!(
        fs::read(diff_install_v2["path"].as_str().unwrap()).unwrap(),
        b"diff-artifact-v2\n"
    );
    let diff_hit_v2 = session.request(&lookup(
        "diff",
        &root,
        "mods/diff/hooks/register.ts",
        &diff_refs,
        "recipe-diff",
    ));
    assert_eq!(diff_hit_v2["hit"], true);
    assert_eq!(diff_hit_v2["path"], diff_install_v2["path"]);
    let old_hit = session.request(&lookup(
        "diff",
        &old_root,
        "mods/diff/hooks/register.ts",
        &diff_refs,
        "recipe-diff",
    ));
    assert_eq!(old_hit["ok"], true);
    assert_eq!(old_hit["hit"], true);
    assert_eq!(old_hit["path"], diff_v1_path);
    assert_eq!(
        fs::read(diff_v1_path.as_str().unwrap()).unwrap(),
        b"diff-artifact-v1\n"
    );

    // A changed shared leaf transitively invalidates both closures containing
    // it, while the app that does not depend on it still hits.
    write_file(&root.join("mods/types/shared.ts"), b"shared-v2\n");
    let diff_shared_miss = session.request(&lookup(
        "diff",
        &root,
        "mods/diff/hooks/register.ts",
        &diff_refs,
        "recipe-diff",
    ));
    assert_eq!(diff_shared_miss["hit"], false);
    let easel_shared_miss = session.request(&lookup(
        "easel",
        &root,
        "mods/easel/hooks/register.ts",
        &easel_refs,
        "recipe-easel",
    ));
    assert_eq!(easel_shared_miss["hit"], false);
    let telemetry_still_hit = session.request(&lookup(
        "telemetry",
        &root,
        "mods/telemetry/hooks/register.ts",
        &telemetry_refs,
        "recipe-telemetry",
    ));
    assert_eq!(telemetry_still_hit["hit"], true);
    assert_eq!(telemetry_still_hit["path"], telemetry_install["path"]);
    session.close();
}

#[test]
fn malformed_requests_missing_inputs_and_bad_catalog_lines_fail_closed() {
    let temp = TempDir::new("invalid");
    let root = temp.path.join("work");
    seed_app(&root, "diff", "leaf\n", "entry\n", None);
    let artifact = temp.path.join("out/entry.js");
    write_file(&artifact, b"artifact\n");
    let cache = temp.path.join("cache");
    let files = app_files("diff", false);
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let entry = "mods/diff/hooks/register.ts";

    let mut session = Session::start(&cache);
    let bad_json = session.request_raw("{not json");
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["hit"], false);

    assert_eq!(
        session.request(&json!({"op":"lookup","app":"diff"}))["ok"],
        false
    );
    assert_eq!(
        session.request(&spec(
            "lookup",
            "diff",
            &root,
            "../escape.ts",
            &file_refs,
            "r",
            None
        ))["ok"],
        false
    );
    assert_eq!(
        session.request(&spec(
            "lookup",
            "diff",
            &root,
            entry,
            &["/absolute.ts"],
            "r",
            None
        ))["ok"],
        false
    );
    assert_eq!(
        session.request(&spec(
            "install",
            "diff",
            &root,
            entry,
            &file_refs,
            "r",
            Some(&temp.path.join("missing.js"))
        ))["ok"],
        false
    );

    // A missing input during install is an error; during lookup it is a miss.
    let missing = "mods/diff/hooks/leaf.ts";
    write_file(&root.join(missing), b"leaf\n");
    assert_eq!(
        session.request(&spec(
            "install",
            "diff",
            &root,
            entry,
            &file_refs,
            "r",
            Some(&artifact)
        ))["ok"],
        true
    );
    fs::remove_file(root.join(missing)).unwrap();
    let missing_lookup =
        session.request(&spec("lookup", "diff", &root, entry, &file_refs, "r", None));
    assert_eq!(missing_lookup["ok"], true);
    assert_eq!(missing_lookup["hit"], false);
    assert_eq!(missing_lookup["reason"], "input_unavailable");
    assert_eq!(
        session.request(&spec(
            "install",
            "diff",
            &root,
            entry,
            &file_refs,
            "r",
            Some(&artifact)
        ))["ok"],
        false
    );
    session.close();

    // Garbage in the persistent JSONL catalog is ignored without crashing or
    // producing a false hit for a tampered record; valid records survive.
    write_file(&root.join(missing), b"leaf\n");
    let catalog = cache.join("catalog.jsonl");
    let existing = fs::read_to_string(&catalog).unwrap();
    fs::write(&catalog, format!("{existing}not-json\n{{\"schema\":1}}\n")).unwrap();
    let mut after = Session::start(&cache);
    let survived = after.request(&spec("lookup", "diff", &root, entry, &file_refs, "r", None));
    assert_eq!(survived["ok"], true);
    assert_eq!(survived["hit"], true);
    assert_eq!(
        after.request(&spec(
            "lookup",
            "diff",
            &root,
            entry,
            &file_refs,
            "other-recipe",
            None
        ))["hit"],
        false
    );
    after.close();
}

#[test]
fn recipe_change_and_closed_input_set_change_miss() {
    let temp = TempDir::new("keys");
    let root = temp.path.join("work");
    seed_app(&root, "diff", "leaf\n", "entry\n", Some("shared\n"));
    let artifact = temp.path.join("out/entry.js");
    write_file(&artifact, b"artifact\n");
    let cache = temp.path.join("cache");
    let files = app_files("diff", false);
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let entry = "mods/diff/hooks/register.ts";

    let mut session = Session::start(&cache);
    let installed = session.request(&spec(
        "install",
        "diff",
        &root,
        entry,
        &file_refs,
        "recipe-a",
        Some(&artifact),
    ));
    assert_eq!(installed["installed"], true);
    assert_eq!(
        session.request(&spec(
            "lookup", "diff", &root, entry, &file_refs, "recipe-a", None
        ))["hit"],
        true
    );
    assert_eq!(
        session.request(&spec(
            "lookup", "diff", &root, entry, &file_refs, "recipe-b", None
        ))["hit"],
        false
    );
    let mut expanded = file_refs.clone();
    expanded.push("mods/types/shared.ts");
    assert_eq!(
        session.request(&spec(
            "lookup", "diff", &root, entry, &expanded, "recipe-a", None
        ))["hit"],
        false
    );
    // Omitting the entry from the request files still pins it automatically.
    let without_entry: Vec<&str> = file_refs
        .iter()
        .copied()
        .filter(|path| *path != entry)
        .collect();
    let implicit_entry = session.request(&spec(
        "lookup",
        "diff",
        &root,
        entry,
        &without_entry,
        "recipe-a",
        None,
    ));
    assert_eq!(implicit_entry["hit"], true);
    session.close();
}

#[test]
fn concurrent_processes_share_cache_and_catalog_without_lost_packs() {
    let temp = TempDir::new("concurrent");
    let root = temp.path.join("work");
    let cache = temp.path.join("cache");
    let mut apps = Vec::new();
    for index in 0..4 {
        let app = format!("app{index}");
        seed_app(
            &root,
            &app,
            &format!("{app}-leaf\n"),
            &format!("{app}-entry\n"),
            None,
        );
        let artifact = temp.path.join(format!("out/{app}.js"));
        write_file(&artifact, format!("{app}-artifact\n").as_bytes());
        apps.push((
            app,
            artifact,
            vec![
                format!("mods/app{index}/hooks/register.ts"),
                format!("mods/app{index}/hooks/leaf.ts"),
                format!("mods/app{index}/hooks/hooks.json"),
            ],
        ));
    }

    let mut sessions: Vec<Session> = (0..apps.len()).map(|_| Session::start(&cache)).collect();
    for (session, (app, artifact, files)) in sessions.iter_mut().zip(apps.iter()) {
        let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
        session.send(&spec(
            "install",
            app,
            &root,
            &format!("mods/{app}/hooks/register.ts"),
            &file_refs,
            "shared-recipe",
            Some(artifact),
        ));
    }
    for session in &mut sessions {
        let response = session.recv();
        assert_eq!(response["ok"], true);
        assert_eq!(response["installed"], true);
    }
    for session in sessions {
        session.close();
    }

    let mut verify = Session::start(&cache);
    for (app, artifact, files) in &apps {
        let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
        let response = verify.request(&spec(
            "lookup",
            app,
            &root,
            &format!("mods/{app}/hooks/register.ts"),
            &file_refs,
            "shared-recipe",
            None,
        ));
        assert_eq!(response["ok"], true);
        assert_eq!(response["hit"], true);
        assert_eq!(
            fs::read(response["path"].as_str().unwrap()).unwrap(),
            fs::read(artifact).unwrap()
        );
    }
    verify.close();
}
