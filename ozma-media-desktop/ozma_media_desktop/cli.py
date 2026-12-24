# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Command-line entry point for the Ozma media desktop presentation."""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys
from typing import Any

from .declarations import (
    DeclarationError,
    Declarations,
    default_spec_dir,
    load_declarations,
)
from .native_process import (
    NativeBackend,
    NativeConfig,
    NativeConfigError,
    resolve_native_bin,
)
from .widget_ir import (
    WidgetIrError,
    default_schema_path,
    export_document,
)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="ozma-media-desktop",
        description=(
            "Ozma media desktop presentation (Tk) over the existing Rust "
            "ozma-media-native playback owner."
        ),
    )
    parser.add_argument(
        "--base-url",
        default=os.environ.get("OZMA_MEDIA_URL", ""),
        help="Controller origin (env OZMA_MEDIA_URL); http:// or https://",
    )
    parser.add_argument(
        "--token-file",
        default=os.environ.get("OZMA_MEDIA_TOKEN_FILE", ""),
        help="Private mode-0600 token file (env OZMA_MEDIA_TOKEN_FILE); values in env OZMA_MEDIA_TOKEN are never used",
    )
    parser.add_argument(
        "--native-bin",
        default=None,
        help="ozma-media-native executable (env OZMA_MEDIA_NATIVE_BIN; default: PATH, then sibling release or debug build)",
    )
    parser.add_argument("--state-dir", default=os.environ.get("OZMA_MEDIA_STATE_DIR") or None,
                        help="Local state directory passed to the native CLI")
    parser.add_argument("--destination", default=os.environ.get("OZMA_MEDIA_DESTINATION") or None,
                        help="Playback destination id passed to the native CLI")
    parser.add_argument("--mpv", default=os.environ.get("OZMA_MPV") or None,
                        help="mpv executable passed to the native CLI")
    parser.add_argument("--headless", action="store_true",
                        help="Ask the native CLI to use mpv null video/audio outputs")
    parser.add_argument("--spec-dir", default=None,
                        help="Directory containing media-application-ir.json and media-interface-intent.json")
    parser.add_argument("--widget-schema", default=None,
                        help="Path to Ozma Widget IR display/ir-v1.schema.json")
    parser.add_argument("--check", action="store_true",
                        help="Validate declarations, Widget IR projection and (when provided) config, then exit")
    parser.add_argument("--dump-widget-ir", nargs="?", const="-", default=None, metavar="PATH",
                        help="Validate and print (or write to PATH) the projected Widget IR export, then exit")
    parser.add_argument("--login", action="store_true",
                        help="Prompt for the owner password with getpass, obtain a bearer token and write a new 0600 token file, then exit")
    parser.add_argument("--token-out", default=None, metavar="PATH",
                        help="New token file path for --login (must not already exist; created mode 0600)")
    parser.add_argument("--username", default=os.environ.get("OZMA_MEDIA_SERVICE_LOGIN_USERNAME") or "media-owner",
                        help="Controller username for --login (default media-owner; password is only read via getpass)")
    return parser


def _run_login_cli(args: argparse.Namespace) -> int:
    from .login import LoginError, ensure_token_destination_available, login_prompt

    if not args.base_url or not str(args.base_url).strip():
        print("error: --base-url URL (or OZMA_MEDIA_URL) is required for --login", file=sys.stderr)
        return 2
    if not args.token_out or not str(args.token_out).strip():
        print("error: --token-out PATH is required for --login (a new file, never overwritten)", file=sys.stderr)
        return 2
    try:
        ensure_token_destination_available(args.token_out)
        summary = login_prompt(args.base_url, args.username, args.token_out)
    except LoginError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    print(
        f"Wrote private token file {summary['token_file']} (mode {summary['mode']}) "
        f"for {summary['username']} at {summary['origin']}"
    )
    return 0


def _schema_path(args: argparse.Namespace) -> Path:
    return Path(args.widget_schema) if args.widget_schema else default_schema_path()


def _spec_dir(args: argparse.Namespace) -> Path:
    return Path(args.spec_dir) if args.spec_dir else default_spec_dir()


def _config_from_args(args: argparse.Namespace, require_auth: bool) -> NativeConfig | None:
    binary = args.native_bin or resolve_native_bin()
    if not args.base_url and not args.token_file and not require_auth:
        return None
    if not binary:
        raise NativeConfigError(
            "ozma-media-native executable not found; use --native-bin or build ../ozma-media-native"
        )
    if require_auth:
        if not args.base_url:
            raise NativeConfigError("--base-url URL (or OZMA_MEDIA_URL) is required")
        if not args.token_file:
            raise NativeConfigError(
                "--token-file PATH (or OZMA_MEDIA_TOKEN_FILE) is required; token values are never accepted"
            )
    elif not args.base_url or not args.token_file:
        raise NativeConfigError("--check with configuration needs both --base-url and --token-file")
    config = NativeConfig(
        native_bin=binary,
        base_url=args.base_url,
        token_file=args.token_file,
        state_dir=args.state_dir,
        destination=args.destination,
        mpv=args.mpv,
        headless=bool(args.headless),
    )
    config.validate()
    return config


def _load(spec_dir: Path, schema_path: Path) -> tuple[Declarations, dict[str, Any]]:
    declarations = load_declarations(spec_dir)
    document = export_document(declarations, schema_path, validate=True)
    return declarations, document


def _emit_dump(document: dict[str, Any], destination: str) -> None:
    text = json.dumps(document, indent=2, sort_keys=False) + "\n"
    if destination == "-":
        sys.stdout.write(text)
        return
    path = Path(destination)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.login:
        return _run_login_cli(args)
    schema_path = _schema_path(args)
    try:
        declarations, document = _load(_spec_dir(args), schema_path)
    except (DeclarationError, WidgetIrError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if args.dump_widget_ir is not None:
        try:
            _emit_dump(document, args.dump_widget_ir)
        except OSError as exc:
            print(f"error: cannot write Widget IR export: {exc}", file=sys.stderr)
            return 2
        return 0

    if args.check:
        try:
            config = _config_from_args(args, require_auth=False)
        except NativeConfigError as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        summary = {
            "ok": True,
            "application_id": declarations.application_id,
            "application_revision": declarations.application_revision,
            "interface_document_id": declarations.interface_document_id,
            "interface_revision": declarations.interface_revision,
            "source_hash": declarations.source_hash,
            "widget_ir_valid": True,
            "widgets": len(document["widgets"]),
            "transport_controls": [
                {
                    "task_id": c.task_id,
                    "control_id": c.control_id,
                    "interface_task_id": c.interface_task_id,
                    "operation": c.operation,
                    "activation": c.activation,
                    "arguments": [a.to_dict() for a in c.arguments],
                    "shortcut": c.shortcut,
                    "reducer_bound": c.reducer_bound,
                    "feedback": c.feedback.to_dict(),
                }
                for c in declarations.transport_controls()
            ],
            "config_checked": config is not None,
            "headless": bool(args.headless),
        }
        print(json.dumps(summary, indent=2))
        return 0

    try:
        config = _config_from_args(args, require_auth=True)
        assert config is not None
    except NativeConfigError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    try:
        import tkinter as tk
    except ImportError as exc:  # pragma: no cover
        print(f"error: Python Tk (tkinter) is required: {exc}", file=sys.stderr)
        return 2

    from .app import MediaDesktopApp

    try:
        root = tk.Tk()
    except tk.TclError as exc:
        print(f"error: cannot open graphical display: {exc}", file=sys.stderr)
        return 2

    backend = NativeBackend(config)
    app = MediaDesktopApp(
        root,
        declarations,
        document["widgets"],
        backend,
        controller_label=config.base_url.strip(),
    )
    backend.start()
    try:
        root.mainloop()
    except KeyboardInterrupt:
        app.request_close()
    return 0


if __name__ == "__main__":  # pragma: no cover
    raise SystemExit(main())
