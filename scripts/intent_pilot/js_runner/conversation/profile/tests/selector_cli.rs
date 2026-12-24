use serde_json::Value;
use std::env;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicUsize, Ordering};

const PACKAGE_DIR: &str = "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot";
const PINNED_ENTRY: &str = "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot/index.js";
const DISPATCH: &str = "posix-path-v1";
const ENV_KEYS: [&str; 6] = [
    "OZMA_JS_ENTRY",
    "OZMA_JS_APP",
    "OZMA_JS_DISPATCH",
    "OZMA_JS_ADDON",
    "OZMA_JS_STATS",
    "OZMA_JS_ATTRIBUTION",
];

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn host() -> PathBuf {
    fixture("mock_host.py")
}

fn preload() -> PathBuf {
    fixture("mock_preload.js")
}

fn addon() -> PathBuf {
    fixture("mock_addon.so")
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_ozma-chat-run")
}

fn temp_path(tag: &str) -> PathBuf {
    let serial = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = if Path::new("/tmp/opencode").is_dir() {
        PathBuf::from("/tmp/opencode")
    } else {
        env::temp_dir()
    };
    base.join(format!(
        "ozma-chat-profile-test-{}-{}-{serial}",
        std::process::id(),
        tag
    ))
}

fn run_selector(
    tag: &str,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> (ExitStatus, String, String, Value) {
    let out = temp_path(tag).with_extension("json");
    let _ = fs::remove_file(&out);
    let mut command = Command::new(binary());
    for key in ENV_KEYS {
        command.env_remove(key);
    }
    command.env("OZMA_MOCK_OUT", &out);
    command.env("MOCK_KEEP", "kept");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.args(args);
    let output = command.output().expect("run ozma-chat-run");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let recorded = fs::read_to_string(&out)
        .map(|text| serde_json::from_str(&text).expect("mock host JSON"))
        .unwrap_or(Value::Null);
    let _ = fs::remove_file(&out);
    (output.status, stdout, stderr, recorded)
}

fn selection_line(stderr: &str) -> Value {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("OZMA_JS_SELECTION "))
        .collect();
    assert_eq!(lines.len(), 1, "expected one selection line in {stderr:?}");
    assert_eq!(
        stderr.trim(),
        lines[0],
        "unexpected extra stderr: {stderr:?}"
    );
    let payload = lines[0].strip_prefix("OZMA_JS_SELECTION ").expect("prefix");
    serde_json::from_str(payload).expect("selection JSON")
}

fn argv_strings(recorded: &Value) -> Vec<String> {
    recorded["argv"]
        .as_array()
        .expect("argv array")
        .iter()
        .map(|item| item.as_str().expect("argv string").to_string())
        .collect()
}

fn ozma_keys(recorded: &Value) -> Vec<String> {
    recorded["ozma_keys"]
        .as_array()
        .expect("ozma_keys array")
        .iter()
        .map(|item| item.as_str().expect("key string").to_string())
        .collect()
}

fn assert_fallback_clean(recorded: &Value) {
    assert!(
        ozma_keys(recorded).is_empty(),
        "fallback leaked OZMA_JS_* keys"
    );
    for key in [
        "OZMA_JS_ENTRY",
        "OZMA_JS_APP",
        "OZMA_JS_DISPATCH",
        "OZMA_JS_ADDON",
        "OZMA_JS_STATS",
        "OZMA_JS_ATTRIBUTION",
    ] {
        assert!(recorded["env"][key].is_null(), "{key} was not cleared");
    }
    assert_eq!(recorded["env"]["MOCK_KEEP"], "kept");
}

fn canonical_package_file(name: &str) -> String {
    fs::canonicalize(Path::new(PACKAGE_DIR).join(name))
        .expect("pinned package file")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn selected_stats_rewrites_argv_and_environment_including_app_path() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let canonical_entry = canonical_package_file("index.js");
    let canonical_app = canonical_package_file("app.js");
    let canonical_addon = fs::canonicalize(addon.clone()).unwrap();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        PINNED_ENTRY,
        "arg one",
        "--flag",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "selected-stats",
        &args,
        &[
            ("OZMA_JS_ENTRY", "ambient-entry"),
            ("OZMA_JS_APP", "ambient-app"),
            ("OZMA_JS_DISPATCH", "ambient-dispatch"),
            ("OZMA_JS_ADDON", "ambient-addon"),
            ("OZMA_JS_STATS", "ambient-stats"),
            ("OZMA_JS_ATTRIBUTION", "ambient-attribution"),
        ],
    );
    assert!(status.success(), "status {status:?}, stderr {stderr}");
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line.as_object().unwrap().len(), 2);
    assert_eq!(line["selected"], Value::Bool(true));
    assert_eq!(line["reason"], Value::String("selected".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            "--require".to_string(),
            preload,
            canonical_entry.clone(),
            "arg one".to_string(),
            "--flag".to_string(),
        ]
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_ENTRY"],
        Value::String(canonical_entry)
    );
    assert_eq!(recorded["env"]["OZMA_JS_APP"], Value::String(canonical_app));
    assert_eq!(
        recorded["env"]["OZMA_JS_DISPATCH"],
        Value::String(DISPATCH.to_string())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_ADDON"],
        Value::String(canonical_addon.to_string_lossy().into_owned())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_STATS"],
        Value::String("1".to_string())
    );
    assert!(recorded["env"]["OZMA_JS_ATTRIBUTION"].is_null());
    assert_eq!(
        ozma_keys(&recorded),
        vec![
            "OZMA_JS_ADDON".to_string(),
            "OZMA_JS_APP".to_string(),
            "OZMA_JS_DISPATCH".to_string(),
            "OZMA_JS_ENTRY".to_string(),
            "OZMA_JS_STATS".to_string(),
        ]
    );
}

#[test]
fn attribution_is_forwarded_only_when_incoming_is_exactly_one_with_stats() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        PINNED_ENTRY,
    ];

    for (incoming, expected) in [("1", Some("1")), ("true", None), ("0", None), ("", None)] {
        let (status, _stdout, stderr, recorded) = run_selector(
            &format!("attribution-{incoming}"),
            &args,
            &[("OZMA_JS_ATTRIBUTION", incoming)],
        );
        assert!(status.success(), "stderr {stderr}");
        let line = selection_line(&stderr);
        assert_eq!(line["selected"], Value::Bool(true));
        if let Some(expected) = expected {
            assert_eq!(
                recorded["env"]["OZMA_JS_ATTRIBUTION"],
                Value::String(expected.to_string())
            );
            assert!(ozma_keys(&recorded).contains(&"OZMA_JS_ATTRIBUTION".to_string()));
        } else {
            assert!(recorded["env"]["OZMA_JS_ATTRIBUTION"].is_null());
            assert!(!ozma_keys(&recorded).contains(&"OZMA_JS_ATTRIBUTION".to_string()));
        }
        assert_eq!(
            recorded["env"]["OZMA_JS_APP"],
            Value::String(canonical_package_file("app.js"))
        );
    }
}

#[test]
fn selected_without_stats_clears_ambient_stats_and_attribution_but_keeps_app_path() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        PINNED_ENTRY,
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "selected-no-stats",
        &args,
        &[
            ("OZMA_JS_STATS", "1"),
            ("OZMA_JS_ATTRIBUTION", "1"),
            ("OZMA_JS_ENTRY", "forged"),
            ("OZMA_JS_APP", "forged"),
            ("OZMA_JS_DISPATCH", "forged"),
            ("OZMA_JS_ADDON", "forged"),
        ],
    );
    assert!(status.success());
    assert!(stdout.is_empty());
    assert!(stderr.is_empty(), "unexpected stderr: {stderr:?}");
    assert!(recorded["env"]["OZMA_JS_STATS"].is_null());
    assert!(recorded["env"]["OZMA_JS_ATTRIBUTION"].is_null());
    assert_eq!(
        recorded["env"]["OZMA_JS_DISPATCH"],
        Value::String(DISPATCH.to_string())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_APP"],
        Value::String(canonical_package_file("app.js"))
    );
    assert!(!ozma_keys(&recorded).contains(&"OZMA_JS_STATS".to_string()));
    assert!(!ozma_keys(&recorded).contains(&"OZMA_JS_ATTRIBUTION".to_string()));
}

#[test]
fn disabled_falls_back_without_preload_and_clears_all_environment_keys() {
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--disable",
        PINNED_ENTRY,
        "hello",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "disabled",
        &args,
        &[
            ("OZMA_JS_ENTRY", "ambient-entry"),
            ("OZMA_JS_APP", "ambient-app"),
            ("OZMA_JS_DISPATCH", "ambient-dispatch"),
            ("OZMA_JS_ADDON", "ambient-addon"),
            ("OZMA_JS_STATS", "1"),
            ("OZMA_JS_ATTRIBUTION", "1"),
        ],
    );
    assert!(status.success());
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("disabled".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![host, PINNED_ENTRY.to_string(), "hello".to_string()]
    );
    assert_fallback_clean(&recorded);
}

#[test]
fn missing_entry_falls_back_and_clears_environment() {
    let missing = temp_path("missing-entry").with_extension("js");
    let _ = fs::remove_file(&missing);
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let missing_string = missing.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &missing_string,
        "a",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "missing-entry",
        &args,
        &[
            ("OZMA_JS_ENTRY", "ambient"),
            ("OZMA_JS_APP", "ambient"),
            ("OZMA_JS_DISPATCH", "ambient"),
            ("OZMA_JS_ADDON", "ambient"),
            ("OZMA_JS_STATS", "1"),
            ("OZMA_JS_ATTRIBUTION", "1"),
        ],
    );
    assert!(status.success());
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("entry_invalid".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![host, missing_string, "a".to_string()]
    );
    assert_fallback_clean(&recorded);
}

#[test]
fn altered_entry_hash_falls_back_as_negative_control() {
    let wrong = temp_path("wrong-entry").with_extension("js");
    fs::write(&wrong, b"not the pinned Copilot entry\n").unwrap();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let wrong_string = wrong.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &wrong_string,
    ];
    let (status, stdout, stderr, recorded) =
        run_selector("wrong-entry", &args, &[("OZMA_JS_ATTRIBUTION", "1")]);
    let _ = fs::remove_file(&wrong);
    assert!(status.success());
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("entry_sha256_mismatch".to_string())
    );
    assert_eq!(argv_strings(&recorded), vec![host, wrong_string]);
    assert_fallback_clean(&recorded);
}

#[test]
fn changed_app_payload_is_rejected_even_with_valid_entry() {
    let dir = temp_path("changed-app");
    fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("index.js");
    fs::copy(PINNED_ENTRY, &entry).unwrap();
    fs::write(dir.join("app.js"), b"changed app payload\n").unwrap();
    let entry_string = entry.to_string_lossy().into_owned();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--low-memory",
        &entry_string,
        "arg",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "changed-app",
        &args,
        &[("OZMA_JS_APP", "ambient"), ("OZMA_JS_ATTRIBUTION", "1")],
    );
    let _ = fs::remove_dir_all(&dir);
    assert!(status.success(), "stderr {stderr}");
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("payload_sha256_mismatch".to_string())
    );
    // Changed payload must not be treated as a matched pinned app for V8 flag.
    assert_eq!(
        argv_strings(&recorded),
        vec![host, entry_string, "arg".to_string()]
    );
    assert_fallback_clean(&recorded);
}

#[test]
fn changed_runtime_asset_is_rejected_with_matching_entry_app_package() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let dir = temp_path("changed-runtime");
    fs::create_dir_all(dir.join("prebuilds/linux-x64")).unwrap();
    let entry = dir.join("index.js");
    fs::copy(PINNED_ENTRY, &entry).unwrap();
    symlink(Path::new(PACKAGE_DIR).join("app.js"), dir.join("app.js")).unwrap();
    symlink(
        Path::new(PACKAGE_DIR).join("package.json"),
        dir.join("package.json"),
    )
    .unwrap();
    symlink(
        Path::new(PACKAGE_DIR).join("npm-loader.js"),
        dir.join("npm-loader.js"),
    )
    .unwrap();
    fs::write(
        dir.join("prebuilds/linux-x64/runtime.node"),
        b"changed runtime asset\n",
    )
    .unwrap();
    let entry_string = entry.to_string_lossy().into_owned();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &entry_string,
    ];
    let (status, _stdout, stderr, recorded) =
        run_selector("changed-runtime", &args, &[("OZMA_JS_ATTRIBUTION", "1")]);
    let _ = fs::remove_dir_all(&dir);
    assert!(status.success(), "stderr {stderr}");
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("payload_sha256_mismatch".to_string())
    );
    assert_eq!(argv_strings(&recorded), vec![host, entry_string]);
    assert_fallback_clean(&recorded);
}

#[test]
fn missing_payload_file_falls_back_as_payload_invalid() {
    let dir = temp_path("missing-app");
    fs::create_dir_all(&dir).unwrap();
    let entry = dir.join("index.js");
    fs::copy(PINNED_ENTRY, &entry).unwrap();
    let entry_string = entry.to_string_lossy().into_owned();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &entry_string,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("missing-app", &args, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert!(status.success());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("payload_invalid".to_string()));
    assert_eq!(argv_strings(&recorded), vec![host, entry_string]);
    assert_fallback_clean(&recorded);
}

#[test]
fn missing_or_relative_addon_preload_falls_back_as_files_invalid() {
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let missing_addon = temp_path("missing-addon").with_extension("so");
    let _ = fs::remove_file(&missing_addon);
    let missing_addon_string = missing_addon.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &missing_addon_string,
        "--stats",
        PINNED_ENTRY,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("missing-addon", &args, &[]);
    assert!(status.success());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("files_invalid".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![host.clone(), PINNED_ENTRY.to_string()]
    );
    assert_fallback_clean(&recorded);

    let addon = addon().to_string_lossy().into_owned();
    let relative_preload = "tests/fixtures/mock_preload.js";
    let args = [
        "--host",
        &host,
        "--preload",
        relative_preload,
        "--addon",
        &addon,
        "--stats",
        PINNED_ENTRY,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("relative-preload", &args, &[]);
    assert!(status.success());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("files_invalid".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![host, PINNED_ENTRY.to_string()]
    );
    assert_fallback_clean(&recorded);
}

#[test]
fn selected_loader_entry_uses_loader_path_and_preserves_direct_mode_fields() {
    assert!(
        Path::new(&format!("{PACKAGE_DIR}/npm-loader.js")).is_file(),
        "pinned npm-loader fixture missing"
    );
    let loader_path = Path::new(PACKAGE_DIR).join("npm-loader.js");
    let loader_string = loader_path.to_string_lossy().into_owned();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let canonical_loader = canonical_package_file("npm-loader.js");
    let canonical_app = canonical_package_file("app.js");
    let canonical_addon = fs::canonicalize(addon.clone()).unwrap();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &loader_string,
        "--version",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "selected-loader",
        &args,
        &[
            ("OZMA_JS_ENTRY", "ambient-entry"),
            ("OZMA_JS_APP", "ambient-app"),
            ("OZMA_JS_ATTRIBUTION", "1"),
        ],
    );
    assert!(status.success(), "status {status:?}, stderr {stderr}");
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(true));
    assert_eq!(line["reason"], Value::String("selected".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            "--require".to_string(),
            preload,
            canonical_loader.clone(),
            "--version".to_string(),
        ]
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_ENTRY"],
        Value::String(canonical_loader)
    );
    assert_eq!(recorded["env"]["OZMA_JS_APP"], Value::String(canonical_app));
    assert_eq!(
        recorded["env"]["OZMA_JS_DISPATCH"],
        Value::String(DISPATCH.to_string())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_ADDON"],
        Value::String(canonical_addon.to_string_lossy().into_owned())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_STATS"],
        Value::String("1".to_string())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_ATTRIBUTION"],
        Value::String("1".to_string())
    );
}

#[test]
fn loader_is_refused_when_optional_native_package_is_present_but_index_is_allowed() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let root = temp_path("native-present");
    let pkg = root.join("pkg");
    fs::create_dir_all(pkg.join("prebuilds/linux-x64")).unwrap();
    fs::create_dir_all(root.join("node_modules/@github/copilot-linux-x64")).unwrap();
    fs::copy(
        Path::new(PACKAGE_DIR).join("npm-loader.js"),
        pkg.join("npm-loader.js"),
    )
    .unwrap();
    fs::copy(
        Path::new(PACKAGE_DIR).join("index.js"),
        pkg.join("index.js"),
    )
    .unwrap();
    symlink(Path::new(PACKAGE_DIR).join("app.js"), pkg.join("app.js")).unwrap();
    symlink(
        Path::new(PACKAGE_DIR).join("package.json"),
        pkg.join("package.json"),
    )
    .unwrap();
    symlink(
        Path::new(PACKAGE_DIR).join("prebuilds/linux-x64/runtime.node"),
        pkg.join("prebuilds/linux-x64/runtime.node"),
    )
    .unwrap();

    let loader_string = pkg.join("npm-loader.js").to_string_lossy().into_owned();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--low-memory",
        &loader_string,
        "tail",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "native-present-loader",
        &args,
        &[("OZMA_JS_APP", "ambient-app"), ("OZMA_JS_ATTRIBUTION", "1")],
    );
    assert!(status.success(), "stderr {stderr}");
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("native_package_present".to_string())
    );
    assert_eq!(
        argv_strings(&recorded),
        vec![host.clone(), loader_string.clone(), "tail".to_string()]
    );
    assert_fallback_clean(&recorded);

    // Direct index.js mode remains allowed even with the native package present.
    let index_string = pkg.join("index.js").to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &index_string,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("native-present-index", &args, &[]);
    assert!(status.success(), "stderr {stderr}");
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(true));
    assert_eq!(line["reason"], Value::String("selected".to_string()));
    assert_eq!(
        recorded["env"]["OZMA_JS_ENTRY"],
        Value::String(
            fs::canonicalize(&index_string)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        )
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_APP"],
        Value::String(canonical_package_file("app.js"))
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_DISPATCH"],
        Value::String(DISPATCH.to_string())
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn changed_npm_loader_rejects_even_direct_index_entry() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let dir = temp_path("changed-loader");
    fs::create_dir_all(dir.join("prebuilds/linux-x64")).unwrap();
    let entry = dir.join("index.js");
    fs::copy(PINNED_ENTRY, &entry).unwrap();
    symlink(Path::new(PACKAGE_DIR).join("app.js"), dir.join("app.js")).unwrap();
    symlink(
        Path::new(PACKAGE_DIR).join("package.json"),
        dir.join("package.json"),
    )
    .unwrap();
    symlink(
        Path::new(PACKAGE_DIR).join("prebuilds/linux-x64/runtime.node"),
        dir.join("prebuilds/linux-x64/runtime.node"),
    )
    .unwrap();
    fs::write(dir.join("npm-loader.js"), b"changed npm-loader payload\n").unwrap();
    let entry_string = entry.to_string_lossy().into_owned();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        &entry_string,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("changed-loader", &args, &[]);
    let _ = fs::remove_dir_all(&dir);
    assert!(status.success(), "stderr {stderr}");
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("payload_sha256_mismatch".to_string())
    );
    assert_eq!(argv_strings(&recorded), vec![host, entry_string]);
    assert_fallback_clean(&recorded);
}

#[test]
fn fallback_uses_specified_host_not_node() {
    let temp = temp_path("fake-node-dir");
    fs::create_dir_all(&temp).unwrap();
    let marker = temp.join("node-was-executed");
    let fake_node = temp.join("node");
    fs::write(
        &fake_node,
        format!("#!/bin/sh\necho node > {}\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_node, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        temp.display(),
        env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string())
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--disable",
        PINNED_ENTRY,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("fake-node", &args, &[("PATH", &path)]);
    let _ = fs::remove_dir_all(&temp);
    assert!(status.success(), "stderr {stderr}");
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(argv_strings(&recorded)[0], host);
    assert!(
        !marker.exists(),
        "selector must execute the specified host, not node"
    );
}

#[test]
fn host_exit_is_propagated_without_retry() {
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--disable",
        PINNED_ENTRY,
    ];
    let (status, _stdout, stderr, recorded) =
        run_selector("exit-code", &args, &[("MOCK_EXIT", "7")]);
    assert_eq!(status.code(), Some(7));
    assert_eq!(
        selection_line(&stderr)["reason"],
        Value::String("disabled".to_string())
    );
    assert_eq!(
        argv_strings(&recorded),
        vec![host, PINNED_ENTRY.to_string()]
    );
}

#[test]
fn invalid_arguments_with_stats_emit_one_reason_without_exec() {
    let host = host().to_string_lossy().into_owned();
    let (status, _stdout, stderr, recorded) =
        run_selector("invalid-args", &["--host", &host, "--stats"], &[]);
    assert_eq!(status.code(), Some(2));
    assert!(recorded.is_null());
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("OZMA_JS_SELECTION "))
        .collect();
    assert_eq!(lines.len(), 1);
    let payload = lines[0].strip_prefix("OZMA_JS_SELECTION ").expect("prefix");
    let line: Value = serde_json::from_str(payload).expect("selection JSON");
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("invalid_arguments".to_string())
    );
}

#[test]
fn entry_named_with_unusual_characters_and_relative_fallback_arg_preserved() {
    let temp = temp_path("odd-args");
    fs::create_dir_all(&temp).unwrap();
    let entry = temp.join("entry with spaces.js");
    fs::write(&entry, b"tiny").unwrap();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let entry_string = entry.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--disable",
        "--",
        &entry_string,
        "arg with spaces",
        "--stats",
        "--disable",
    ];
    let (status, _stdout, stderr, recorded) = run_selector("odd-args", &args, &[]);
    let _ = fs::remove_dir_all(&temp);
    assert!(status.success());
    assert!(stderr.is_empty());
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            entry_string,
            "arg with spaces".to_string(),
            "--stats".to_string(),
            "--disable".to_string(),
        ]
    );
}

#[test]
fn low_memory_selected_places_optimize_flag_before_require() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let canonical_entry = canonical_package_file("index.js");
    let canonical_addon = fs::canonicalize(addon.clone()).unwrap();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--low-memory",
        PINNED_ENTRY,
        "tail",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "low-memory-selected",
        &args,
        &[("OZMA_JS_ATTRIBUTION", "forged")],
    );
    assert!(status.success(), "stderr {stderr}");
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(true));
    assert_eq!(line["reason"], Value::String("selected".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            "--optimize-for-size".to_string(),
            "--require".to_string(),
            preload,
            canonical_entry,
            "tail".to_string(),
        ]
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_DISPATCH"],
        Value::String(DISPATCH.to_string())
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_STATS"],
        Value::String("1".to_string())
    );
    assert!(recorded["env"]["OZMA_JS_ATTRIBUTION"].is_null());
    assert_eq!(
        recorded["env"]["OZMA_JS_APP"],
        Value::String(canonical_package_file("app.js"))
    );
    assert_eq!(
        recorded["env"]["OZMA_JS_ADDON"],
        Value::String(canonical_addon.to_string_lossy().into_owned())
    );
}

#[test]
fn low_memory_is_independent_of_disable_for_matched_pinned_payload() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--disable",
        "--low-memory",
        PINNED_ENTRY,
        "x",
    ];
    let (status, stdout, stderr, recorded) = run_selector(
        "low-memory-disabled",
        &args,
        &[("OZMA_JS_ATTRIBUTION", "1")],
    );
    assert!(status.success(), "stderr {stderr}");
    assert!(stdout.is_empty());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("disabled".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            "--optimize-for-size".to_string(),
            PINNED_ENTRY.to_string(),
            "x".to_string(),
        ]
    );
    assert_fallback_clean(&recorded);
}

#[test]
fn low_memory_does_not_add_v8_flag_for_unrecognized_or_missing_entry() {
    let wrong = temp_path("low-memory-wrong").with_extension("js");
    fs::write(&wrong, b"not pinned\n").unwrap();
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let wrong_string = wrong.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--low-memory",
        &wrong_string,
        "arg",
    ];
    let (status, _stdout, stderr, recorded) = run_selector("low-memory-wrong", &args, &[]);
    let _ = fs::remove_file(&wrong);
    assert!(status.success());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(
        line["reason"],
        Value::String("entry_sha256_mismatch".to_string())
    );
    assert_eq!(
        argv_strings(&recorded),
        vec![host.clone(), wrong_string, "arg".to_string()]
    );
    assert_fallback_clean(&recorded);

    let missing = temp_path("low-memory-missing").with_extension("js");
    let missing_string = missing.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        "--stats",
        "--low-memory",
        &missing_string,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("low-memory-missing", &args, &[]);
    assert!(status.success());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("entry_invalid".to_string()));
    assert_eq!(argv_strings(&recorded), vec![host, missing_string]);
    assert_fallback_clean(&recorded);
}

#[test]
fn low_memory_matched_entry_passes_flag_on_files_fallback_without_preload() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let missing_addon = temp_path("low-memory-addon").with_extension("so");
    let missing_addon_string = missing_addon.to_string_lossy().into_owned();
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &missing_addon_string,
        "--stats",
        "--low-memory",
        PINNED_ENTRY,
    ];
    let (status, _stdout, stderr, recorded) = run_selector("low-memory-files", &args, &[]);
    assert!(status.success());
    let line = selection_line(&stderr);
    assert_eq!(line["selected"], Value::Bool(false));
    assert_eq!(line["reason"], Value::String("files_invalid".to_string()));
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            "--optimize-for-size".to_string(),
            PINNED_ENTRY.to_string(),
        ]
    );
    assert_fallback_clean(&recorded);
}

#[test]
fn low_memory_after_entry_is_passed_as_application_argument() {
    assert!(
        Path::new(PINNED_ENTRY).is_file(),
        "pinned entry fixture missing"
    );
    let host = host().to_string_lossy().into_owned();
    let preload = preload().to_string_lossy().into_owned();
    let addon = addon().to_string_lossy().into_owned();
    let canonical_entry = canonical_package_file("index.js");
    let args = [
        "--host",
        &host,
        "--preload",
        &preload,
        "--addon",
        &addon,
        PINNED_ENTRY,
        "--low-memory",
    ];
    let (status, _stdout, stderr, recorded) = run_selector("low-memory-tail", &args, &[]);
    assert!(status.success());
    assert!(stderr.is_empty());
    assert_eq!(
        argv_strings(&recorded),
        vec![
            host,
            "--require".to_string(),
            preload,
            canonical_entry,
            "--low-memory".to_string(),
        ]
    );
}
