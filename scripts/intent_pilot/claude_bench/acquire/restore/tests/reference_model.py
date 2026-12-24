"""Independent Python reference model for the restore-session protocol.

This module intentionally does not import or call the Rust crate. It models the
same documented state machine from scratch so integration tests can compare
the CLI against an independently written implementation.
"""
import copy
import hashlib
import json
import re

SNAPSHOT_FORMAT = "ozma.session.snapshot"
SNAPSHOT_VERSION = 1
REDACTED = "[REDACTED]"
OP_STATES = ("prepared", "sent", "committed", "aborted")
OP_KEYS = {
    "request_id", "idempotency_id", "tool", "request_sha256", "state",
    "authorized", "reconciliation_required", "result", "result_sha256",
    "attempts",
}
STATE_KEYS = {
    "generation", "permission_epoch", "transcript", "permissions",
    "operations", "pending_config", "pending_credentials",
}
ENVELOPE_KEYS = {"format", "version", "generation", "sha256", "state"}
HEX64 = re.compile(r"^[0-9a-f]{64}$")


def canonical(obj):
    return json.dumps(
        obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
        allow_nan=False,
    ).encode("utf-8")


def sha_obj(obj):
    return hashlib.sha256(canonical(obj)).hexdigest()


def _is_int(v):
    return type(v) is int and v >= 0


def _is_str(v):
    return isinstance(v, str)


def _nonempty_str(v):
    return isinstance(v, str) and v != ""


class Reject(Exception):
    def __init__(self, code):
        super().__init__(code)
        self.code = code


def _truncated_json_error(text, exc):
    if exc.msg.startswith("Unterminated string"):
        return True
    if exc.pos >= len(text):
        return True
    tail = text[exc.pos:]
    for keyword in ("true", "false", "null"):
        if tail and keyword.startswith(tail):
            return True
    if re.fullmatch(r"-?\d+(\.\d*)?([eE][+-]?\d*)?", tail):
        return True
    return bool(re.search(r"[0-9]\s*$", text) or tail in ("-", "+"))


def _validate_state_value(state):
    if not isinstance(state, dict) or set(state.keys()) != STATE_KEYS:
        raise Reject("corrupt_state")
    if not _is_int(state["generation"]) or not _is_int(state["permission_epoch"]):
        raise Reject("corrupt_state")
    epoch = state["permission_epoch"]

    transcript_ids = set()
    if not isinstance(state["transcript"], list):
        raise Reject("corrupt_state")
    for rec in state["transcript"]:
        if not isinstance(rec, dict) or set(rec.keys()) != {"id", "role", "content"}:
            raise Reject("corrupt_state")
        if not all(_is_str(rec[k]) for k in ("id", "role", "content")):
            raise Reject("corrupt_state")
        if not rec["id"] or not rec["role"] or rec["id"] in transcript_ids:
            raise Reject("corrupt_state")
        transcript_ids.add(rec["id"])

    if not isinstance(state["permissions"], dict):
        raise Reject("corrupt_state")
    for key, dec in state["permissions"].items():
        if not _is_str(key) or key == "" or not isinstance(dec, dict):
            raise Reject("corrupt_state")
        if set(dec.keys()) != {"decision", "epoch"}:
            raise Reject("corrupt_state")
        if dec["decision"] not in ("allow", "deny") or not _is_int(dec["epoch"]):
            raise Reject("corrupt_state")
        if dec["epoch"] > epoch:
            raise Reject("corrupt_state")

    for field in ("pending_config", "pending_credentials"):
        table = state[field]
        if not isinstance(table, dict):
            raise Reject("corrupt_state")
        for key, val in table.items():
            if not _is_str(key) or key == "" or not _is_str(val):
                raise Reject("corrupt_state")

    if not isinstance(state["operations"], list):
        raise Reject("corrupt_state")
    req_ids, idem_ids = set(), set()
    for op in state["operations"]:
        if not isinstance(op, dict) or set(op.keys()) != OP_KEYS:
            raise Reject("corrupt_state")
        for field in ("request_id", "idempotency_id", "tool", "request_sha256", "state"):
            if not _nonempty_str(op[field]):
                raise Reject("corrupt_state")
        if not _is_str(op["request_sha256"]) or not HEX64.match(op["request_sha256"]):
            raise Reject("corrupt_state")
        if type(op["authorized"]) is not bool or type(op["reconciliation_required"]) is not bool:
            raise Reject("corrupt_state")
        if not _is_int(op["attempts"]):
            raise Reject("corrupt_state")
        if op["request_id"] in req_ids or op["idempotency_id"] in idem_ids:
            raise Reject("corrupt_state")
        req_ids.add(op["request_id"])
        idem_ids.add(op["idempotency_id"])
        st = op["state"]
        if st not in OP_STATES:
            raise Reject("corrupt_state")
        if st == "prepared":
            if op["reconciliation_required"] or op["result"] is not None or op["result_sha256"] is not None:
                raise Reject("corrupt_state")
        elif st == "sent":
            if (op["attempts"] < 1 or op["authorized"] or op["result"] is not None
                    or op["result_sha256"] is not None):
                raise Reject("corrupt_state")
        elif st == "committed":
            if (op["attempts"] < 1 or op["authorized"] or op["reconciliation_required"]
                    or op["result"] is None or not _is_str(op["result_sha256"])
                    or not HEX64.match(op["result_sha256"])
                    or op["result_sha256"] != sha_obj(op["result"])):
                raise Reject("corrupt_state")
        else:  # aborted
            if (op["authorized"] or op["reconciliation_required"] or op["result"] is not None
                    or op["result_sha256"] is not None):
                raise Reject("corrupt_state")
    return state


def decode_snapshot_bytes(data):
    """Verify snapshot bytes and return (envelope dict, state dict)."""
    if not data.strip():
        raise Reject("truncated_or_partial")
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise Reject("corrupt_json") from exc
    try:
        value = json.loads(text, parse_constant=lambda _c: (_ for _ in ()).throw(ValueError("const")))
    except json.JSONDecodeError as exc:
        if _truncated_json_error(text, exc):
            raise Reject("truncated_or_partial") from exc
        raise Reject("corrupt_json") from exc
    except ValueError as exc:
        raise Reject("corrupt_json") from exc
    if not isinstance(value, dict):
        raise Reject("corrupt_envelope")
    fmt = value.get("format")
    if fmt is None or not isinstance(fmt, str):
        raise Reject("corrupt_envelope")
    if fmt != SNAPSHOT_FORMAT:
        raise Reject("unknown_schema")
    ver = value.get("version")
    if not _is_int(ver):
        raise Reject("corrupt_envelope")
    if ver != SNAPSHOT_VERSION:
        raise Reject("unknown_schema")
    if set(value.keys()) != ENVELOPE_KEYS:
        raise Reject("corrupt_envelope")
    if not _is_int(value["generation"]):
        raise Reject("corrupt_envelope")
    if not _is_str(value["sha256"]):
        raise Reject("corrupt_envelope")
    state_val = value["state"]
    try:
        actual = sha_obj(state_val)
    except (ValueError, TypeError):
        raise Reject("corrupt_json")
    if value["sha256"] != actual:
        raise Reject("checksum_mismatch")
    _validate_state_value(state_val)
    if state_val["generation"] != value["generation"]:
        raise Reject("corrupt_envelope")
    return value, copy.deepcopy(state_val)


def encode_snapshot(state):
    sha = sha_obj(state)
    envelope = {
        "format": SNAPSHOT_FORMAT,
        "version": SNAPSHOT_VERSION,
        "generation": state["generation"],
        "sha256": sha,
        "state": copy.deepcopy(state),
    }
    return canonical(envelope), sha


def restore_transform(state, epoch):
    state = copy.deepcopy(state)
    snapshot_sha = sha_obj(state)
    old = state["permission_epoch"]
    changed = False
    if epoch is not None:
        if epoch < old:
            raise Reject("epoch_regression")
        if epoch > old:
            state["permission_epoch"] = epoch
            changed = True
    prepared, sent, committed = [], [], []
    for op in state["operations"]:
        if op["state"] == "prepared":
            op["authorized"] = False
            prepared.append(op["request_id"])
        elif op["state"] == "sent":
            op["reconciliation_required"] = True
            sent.append(op["request_id"])
        elif op["state"] == "committed":
            committed.append(op["request_id"])
    prepared.sort()
    sent.sort()
    committed.sort()
    return state, {
        "ok": True,
        "op": "restore",
        "accepted": True,
        "generation": state["generation"],
        "permission_epoch": state["permission_epoch"],
        "epoch_changed": changed,
        "version": SNAPSHOT_VERSION,
        "snapshot_sha256": snapshot_sha,
        "replayed": 0,
        "sent_requiring_reconciliation": sent,
        "prepared_requiring_authorization": prepared,
        "committed_operations": committed,
    }


class Model:
    def __init__(self):
        self.state = {
            "generation": 0,
            "permission_epoch": 0,
            "transcript": [],
            "permissions": {},
            "operations": [],
            "pending_config": {},
            "pending_credentials": {},
        }
        self.fs = {}

    # -- helpers ---------------------------------------------------------
    def _err(self, op, code):
        return {"ok": False, "op": op, "error": code}

    def _find_op(self, request_id):
        for index, op in enumerate(self.state["operations"]):
            if op["request_id"] == request_id:
                return index
        return None

    def _secrets(self):
        vals = set()
        for table in (self.state["pending_config"], self.state["pending_credentials"]):
            for v in table.values():
                if v:
                    vals.add(v)
        return sorted(vals, key=lambda s: (-len(s), s))

    def _redact(self, text):
        out, changed = text, False
        for secret in self._secrets():
            if secret in out:
                out = out.replace(secret, REDACTED)
                changed = True
        return out, changed

    def _scrub(self):
        for rec in self.state["transcript"]:
            rec["content"], _ = self._redact(rec["content"])

    # -- protocol --------------------------------------------------------
    def handle_line(self, line):
        if not line.strip():
            return None
        try:
            req = json.loads(line, parse_constant=lambda _c: (_ for _ in ()).throw(ValueError("const")))
        except (json.JSONDecodeError, ValueError):
            return {"ok": False, "op": None, "error": "invalid_json"}
        return self.handle(req)

    def handle(self, req):
        if not isinstance(req, dict) or not isinstance(req.get("op"), str):
            return self._err(None, "invalid_request")
        op = req["op"]
        handler = getattr(self, "_op_" + op, None)
        if handler is None or op.startswith("_"):
            return self._err(op, "unknown_op")
        return handler(req)

    def _op_status(self, _req):
        ops = []
        for op in sorted(self.state["operations"], key=lambda o: o["request_id"]):
            ops.append({
                "request_id": op["request_id"],
                "idempotency_id": op["idempotency_id"],
                "tool": op["tool"],
                "state": op["state"],
                "request_sha256": op["request_sha256"],
                "result_sha256": op["result_sha256"],
                "attempts": op["attempts"],
                "authorized": op["authorized"],
                "reconciliation_required": op["reconciliation_required"],
            })
        perms = [
            {"key": k, "decision": v["decision"], "epoch": v["epoch"]}
            for k, v in sorted(self.state["permissions"].items())
        ]
        return {
            "ok": True, "op": "status",
            "generation": self.state["generation"],
            "permission_epoch": self.state["permission_epoch"],
            "transcript_count": len(self.state["transcript"]),
            "operations": ops,
            "permissions": perms,
            "pending_config_keys": sorted(self.state["pending_config"].keys()),
            "pending_credential_names": sorted(self.state["pending_credentials"].keys()),
        }

    def _op_transcript_append(self, req):
        rid, role, content = req.get("id"), req.get("role"), req.get("content")
        if not _nonempty_str(rid) or not _nonempty_str(role) or not isinstance(content, str):
            return self._err("transcript_append", "invalid_request")
        if any(rec["id"] == rid for rec in self.state["transcript"]):
            return self._err("transcript_append", "duplicate_transcript_id")
        red, changed = self._redact(content)
        self.state["transcript"].append({"id": rid, "role": role, "content": red})
        return {"ok": True, "op": "transcript_append", "id": rid, "content": red, "redacted": changed}

    def _op_transcript_list(self, _req):
        recs = [
            {"id": r["id"], "role": r["role"], "content": self._redact(r["content"])[0]}
            for r in self.state["transcript"]
        ]
        return {"ok": True, "op": "transcript_list", "records": recs}

    def _set_pending(self, req, credential):
        op = "set_pending_credential" if credential else "set_pending_config"
        field = "name" if credential else "key"
        key, value = req.get(field), req.get("value")
        if not _nonempty_str(key) or not isinstance(value, str):
            return self._err(op, "invalid_request")
        table = self.state["pending_credentials" if credential else "pending_config"]
        table[key] = value
        self._scrub()
        out = {"ok": True, "op": op, "redacted": True}
        out[field] = key
        return out

    def _op_set_pending_config(self, req):
        return self._set_pending(req, False)

    def _op_set_pending_credential(self, req):
        return self._set_pending(req, True)

    def _op_clear_pending(self, req):
        kind, key = req.get("kind"), req.get("key")
        if not _nonempty_str(kind) or not _nonempty_str(key):
            return self._err("clear_pending", "invalid_request")
        if kind == "config":
            table = self.state["pending_config"]
        elif kind == "credential":
            table = self.state["pending_credentials"]
        else:
            return self._err("clear_pending", "invalid_request")
        if key not in table:
            return self._err("clear_pending", "not_found")
        del table[key]
        return {"ok": True, "op": "clear_pending", "kind": kind, "key": key}

    def _op_grant_permission(self, req):
        key, decision, epoch = req.get("key"), req.get("decision"), req.get("epoch")
        if (not _nonempty_str(key) or not isinstance(decision, str) or decision not in ("allow", "deny")
                or not _is_int(epoch)):
            return self._err("grant_permission", "invalid_request")
        if epoch != self.state["permission_epoch"]:
            return self._err("grant_permission", "stale_epoch")
        self.state["permissions"][key] = {"decision": decision, "epoch": epoch}
        return {"ok": True, "op": "grant_permission", "key": key, "decision": decision, "epoch": epoch}

    def _op_advance_epoch(self, req):
        epoch = req.get("epoch")
        if not _is_int(epoch):
            return self._err("advance_epoch", "invalid_request")
        if epoch <= self.state["permission_epoch"]:
            return self._err("advance_epoch", "invalid_epoch")
        self.state["permission_epoch"] = epoch
        stale = sum(1 for d in self.state["permissions"].values() if d["epoch"] != epoch)
        return {"ok": True, "op": "advance_epoch", "permission_epoch": epoch, "stale_permissions": stale}

    def _op_check_permission(self, req):
        key = req.get("key")
        if not _nonempty_str(key):
            return self._err("check_permission", "invalid_request")
        current = self.state["permission_epoch"]
        entry = self.state["permissions"].get(key)
        if entry is not None and entry["epoch"] == current:
            allowed = entry["decision"] == "allow"
            return {
                "ok": True, "op": "check_permission", "key": key, "allowed": allowed,
                "requires_reapproval": False, "decision": entry["decision"],
                "decision_epoch": entry["epoch"],
            }
        if entry is not None:
            return {
                "ok": True, "op": "check_permission", "key": key, "allowed": False,
                "requires_reapproval": True, "decision": None,
                "decision_epoch": entry["epoch"],
            }
        return {
            "ok": True, "op": "check_permission", "key": key, "allowed": False,
            "requires_reapproval": True, "decision": None, "decision_epoch": None,
        }

    def _op_prepare(self, req):
        rid, idem, tool = req.get("request_id"), req.get("idempotency_id"), req.get("tool")
        if not _nonempty_str(rid) or not _nonempty_str(idem) or not _nonempty_str(tool):
            return self._err("prepare", "invalid_request")
        request = req.get("request")
        if request is None:
            return self._err("prepare", "invalid_request")
        request_sha = sha_obj(request)
        existing = None
        for op in self.state["operations"]:
            if op["idempotency_id"] == idem:
                existing = op
                break
        if existing is not None:
            if (existing["request_id"] == rid and existing["request_sha256"] == request_sha
                    and existing["tool"] == tool):
                if existing["state"] == "committed":
                    return {
                        "ok": True, "op": "prepare", "deduplicated": True,
                        "request_id": existing["request_id"],
                        "idempotency_id": existing["idempotency_id"],
                        "state": "committed", "result": copy.deepcopy(existing["result"]),
                        "result_sha256": existing["result_sha256"],
                        "attempts": existing["attempts"],
                    }
                return self._err("prepare", "duplicate_idempotency")
            return self._err("prepare", "idempotency_conflict")
        if any(op["request_id"] == rid for op in self.state["operations"]):
            return self._err("prepare", "duplicate_request")
        self.state["operations"].append({
            "request_id": rid, "idempotency_id": idem, "tool": tool,
            "request_sha256": request_sha, "state": "prepared", "authorized": False,
            "reconciliation_required": False, "result": None, "result_sha256": None,
            "attempts": 0,
        })
        return {
            "ok": True, "op": "prepare", "deduplicated": False, "request_id": rid,
            "idempotency_id": idem, "state": "prepared", "request_sha256": request_sha,
            "attempts": 0,
        }

    def _op_authorize(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("authorize", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("authorize", "not_found")
        if req.get("explicit") is not True:
            return self._err("authorize", "explicit_authorization_required")
        op = self.state["operations"][index]
        if op["state"] != "prepared":
            return self._err("authorize", "invalid_state")
        op["authorized"] = True
        return {"ok": True, "op": "authorize", "request_id": rid, "state": "prepared", "authorized": True}

    def _op_send(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("send", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("send", "not_found")
        op = self.state["operations"][index]
        if op["state"] != "prepared":
            return self._err("send", "invalid_state")
        if not op["authorized"]:
            return self._err("send", "authorization_required")
        op["state"] = "sent"
        op["authorized"] = False
        op["reconciliation_required"] = False
        op["attempts"] += 1
        return {"ok": True, "op": "send", "request_id": rid, "state": "sent", "attempts": op["attempts"]}

    def _op_complete(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("complete", "invalid_request")
        result = req.get("result")
        if result is None:
            return self._err("complete", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("complete", "not_found")
        op = self.state["operations"][index]
        if op["state"] != "sent":
            return self._err("complete", "invalid_state")
        if op["reconciliation_required"]:
            return self._err("complete", "reconciliation_required")
        sha = sha_obj(result)
        op["state"] = "committed"
        op["result"] = copy.deepcopy(result)
        op["result_sha256"] = sha
        op["reconciliation_required"] = False
        op["authorized"] = False
        return {
            "ok": True, "op": "complete", "request_id": rid, "state": "committed",
            "result_sha256": sha, "attempts": op["attempts"],
        }

    def _op_abort(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("abort", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("abort", "not_found")
        op = self.state["operations"][index]
        if op["state"] != "sent":
            return self._err("abort", "invalid_state")
        if op["reconciliation_required"]:
            return self._err("abort", "reconciliation_required")
        op["state"] = "aborted"
        op["reconciliation_required"] = False
        op["authorized"] = False
        return {"ok": True, "op": "abort", "request_id": rid, "state": "aborted", "attempts": op["attempts"]}

    def _op_cancel(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("cancel", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("cancel", "not_found")
        op = self.state["operations"][index]
        if op["state"] != "prepared":
            return self._err("cancel", "invalid_state")
        op["state"] = "aborted"
        op["authorized"] = False
        op["reconciliation_required"] = False
        return {"ok": True, "op": "cancel", "request_id": rid, "state": "aborted", "attempts": op["attempts"]}

    def _op_reconcile(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("reconcile", "invalid_request")
        probe = req.get("probe")
        if not isinstance(probe, dict):
            return self._err("reconcile", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("reconcile", "not_found")
        op = self.state["operations"][index]
        if op["state"] != "sent":
            return self._err("reconcile", "invalid_state")
        if not op["reconciliation_required"]:
            return self._err("reconcile", "reconciliation_not_required")
        status = probe.get("status")
        if not isinstance(status, str):
            return self._err("reconcile", "invalid_probe")
        if status == "absent":
            op["state"] = "aborted"
            op["reconciliation_required"] = False
            op["authorized"] = False
            return {
                "ok": True, "op": "reconcile", "request_id": rid, "adopted": False,
                "state": "aborted", "result_sha256": None, "attempts": op["attempts"],
            }
        if status == "committed":
            probe_sha = probe.get("request_sha256")
            if not isinstance(probe_sha, str):
                return self._err("reconcile", "invalid_probe")
            if probe_sha != op["request_sha256"]:
                return self._err("reconcile", "probe_hash_mismatch")
            result = probe.get("result")
            if result is None:
                return self._err("reconcile", "invalid_probe")
            sha = sha_obj(result)
            op["state"] = "committed"
            op["result"] = copy.deepcopy(result)
            op["result_sha256"] = sha
            op["reconciliation_required"] = False
            op["authorized"] = False
            return {
                "ok": True, "op": "reconcile", "request_id": rid, "adopted": True,
                "state": "committed", "result_sha256": sha, "attempts": op["attempts"],
            }
        return self._err("reconcile", "invalid_probe")

    def _op_retry(self, req):
        rid = req.get("request_id")
        if not _nonempty_str(rid):
            return self._err("retry", "invalid_request")
        index = self._find_op(rid)
        if index is None:
            return self._err("retry", "not_found")
        op = self.state["operations"][index]
        if op["state"] == "committed":
            sha = req.get("request_sha256")
            if not isinstance(sha, str):
                return self._err("retry", "invalid_request")
            if sha != op["request_sha256"]:
                return self._err("retry", "idempotency_conflict")
            return {
                "ok": True, "op": "retry", "deduplicated": True, "request_id": rid,
                "state": "committed", "result": copy.deepcopy(op["result"]),
                "result_sha256": op["result_sha256"], "attempts": op["attempts"],
            }
        if op["state"] == "aborted":
            if op["reconciliation_required"]:
                return self._err("retry", "reconciliation_required")
            op["state"] = "prepared"
            op["authorized"] = False
            op["reconciliation_required"] = False
            return {
                "ok": True, "op": "retry", "deduplicated": False, "request_id": rid,
                "state": "prepared", "attempts": op["attempts"],
            }
        if op["state"] == "sent":
            return self._err("retry", "reconciliation_required")
        return self._err("retry", "invalid_state")

    def _op_checkpoint(self, req):
        path = req.get("path")
        if not _nonempty_str(path):
            return self._err("checkpoint", "invalid_request")
        nxt = copy.deepcopy(self.state)
        nxt["generation"] += 1
        data, sha = encode_snapshot(nxt)
        self.fs[path] = data
        self.state = nxt
        return {
            "ok": True, "op": "checkpoint", "path": path, "generation": nxt["generation"],
            "sha256": sha, "version": SNAPSHOT_VERSION, "bytes": len(data),
        }

    def _op_restore(self, req):
        path = req.get("path")
        if not _nonempty_str(path):
            return self._err("restore", "invalid_request")
        epoch = req.get("epoch")
        if epoch is not None and not _is_int(epoch):
            return self._err("restore", "invalid_request")
        if path not in self.fs:
            return {"ok": False, "op": "restore", "accepted": False, "error": "snapshot_unreadable"}
        try:
            _envelope, state = decode_snapshot_bytes(self.fs[path])
            state, report = restore_transform(state, epoch)
        except Reject as exc:
            return {"ok": False, "op": "restore", "accepted": False, "error": exc.code}
        self.state = state
        return report
