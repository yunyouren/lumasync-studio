#!/usr/bin/env python3
"""Minimal external plugin bridge example for Lumasync Studio (Rust v3).

Reads JSON settings from stdin (optional) and prints a JSON card object to stdout.
Alternatively, set `"output": "png"` in the manifest and write raw PNG bytes to stdout.
"""
import datetime as dt
import json
import sys


def main() -> None:
    raw = sys.stdin.read().strip()
    settings = json.loads(raw) if raw else {}
    msg = str(settings.get("message") or "你好，来自外部插件")
    now = dt.datetime.now().strftime("%H:%M:%S")
    card = {
        "badge": "EXT PLUGIN",
        "title": msg,
        "body": f"外部脚本实时响应 · {now}",
        "accent": "#38d9ff",
    }
    sys.stdout.write(json.dumps(card, ensure_ascii=False))


if __name__ == "__main__":
    main()
