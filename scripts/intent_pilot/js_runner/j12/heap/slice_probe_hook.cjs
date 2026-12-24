"use strict";

/*
 * Small opt-in CJS observer for the J12 string-slices control.
 *
 * Loaded in addition to heap_hook.cjs via an explicit --require flag. It is
 * inert unless J12_HEAP_PROFILE=1 and J12_CONTROL_DIR are set. It records
 * only process identity and accepted Node/V8 option names (no paths, values,
 * prompts or content), used to verify that --no-string-slices reached the
 * launcher and the process.execPath terminal child.
 */

const fs = require("node:fs");
const path = require("node:path");

function enabled() {
  return process.env.J12_HEAP_PROFILE === "1" &&
    typeof process.env.J12_CONTROL_DIR === "string" &&
    process.env.J12_CONTROL_DIR.length > 0;
}

function baseName(value) {
  if (typeof value !== "string" || value.length === 0) return null;
  return path.basename(value);
}

function readJson(file) {
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch {
    return null;
  }
}

function writeAtomicJson(target, value) {
  const tmp = target + ".tmp." + process.pid + "." + Math.random().toString(36).slice(2);
  fs.writeFileSync(tmp, JSON.stringify(value, null, 2) + "\n", {
    encoding: "utf8",
    mode: 0o600,
    flag: "wx",
  });
  fs.renameSync(tmp, target);
}

function optionNames(execArgv) {
  if (!Array.isArray(execArgv)) return [];
  const names = [];
  for (const arg of execArgv) {
    if (typeof arg !== "string") continue;
    if (/^--?[A-Za-z][A-Za-z0-9-]*$/.test(arg) && !names.includes(arg)) {
      names.push(arg);
    }
  }
  names.sort();
  return names;
}

if (enabled()) {
  try {
    const control = process.env.J12_CONTROL_DIR;
    fs.mkdirSync(control, { recursive: true, mode: 0o700 });
    try {
      fs.chmodSync(control, 0o700);
    } catch {}
    const script = baseName(process.argv[1]);
    const execBase = baseName(process.execPath);
    const execArgv = Array.isArray(process.execArgv) ? process.execArgv : [];
    let role = null;
    if (script === "npm-loader.js" && execBase === "ozma-js") {
      role = "launcher";
    } else if (
      script === "index.js" &&
      execBase === "ozma-js" &&
      process.env.COPILOT_RUN_APP === "1"
    ) {
      const loaderFile = readJson(path.join(control, "loader.pid.json"));
      const loaderPid = loaderFile && Number.isInteger(loaderFile.pid) ? loaderFile.pid : null;
      if (loaderPid !== null && process.ppid === loaderPid) {
        role = "terminal_child";
      }
    }
    if (role !== null) {
      const disabled = execArgv.includes("--no-string-slices");
      const explicitlyEnabled = execArgv.includes("--string-slices");
      const mode = disabled ? "disabled" : (explicitlyEnabled ? "enabled" : "default");
      const record = {
        schema: 1,
        role,
        pid: process.pid,
        ppid: process.ppid,
        exec_basename: execBase,
        script_basename: script,
        node_version: process.version,
        v8_version: process.versions.v8,
        exec_argv_option_names: optionNames(execArgv),
        string_slices_disabled_flag_present: disabled,
        string_slices_enabled_flag_present: explicitlyEnabled,
        string_slices_mode: mode,
        require_flag_count: execArgv.filter((a) => a === "--require" || a === "-r").length,
        inspector_flag_present: execArgv.some(
          (arg) => typeof arg === "string" &&
            (arg === "--inspect" || arg === "--inspect-brk" ||
              arg.startsWith("--inspect=") || arg.startsWith("--inspect-brk=") ||
              arg === "--debug" || arg.startsWith("--debug="))
        ),
      };
      writeAtomicJson(path.join(control, `slice_probe_${process.pid}.json`), record);
    }
  } catch {}
}
