#!/usr/bin/env python3
"""PTY smoke for the optional terminal console.

Usage: python3 tests/tui-pty-smoke.py [path/to/glyph-pool-miner]

The gateway is deliberately unreachable: this checks terminal lifecycle, not
network behavior. No production gateway or provider is touched.
"""
import fcntl
import os
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

BIN = sys.argv[1] if len(sys.argv) > 1 else "target/debug/glyph-pool-miner"
STATE = tempfile.mkdtemp(prefix="tui-pty-state-")
ENV = dict(
    os.environ,
    TERM="xterm-256color",
    GLYPH_POOL_LOG_FILE=tempfile.mktemp(prefix="tui-pty-log-"),
    GLYPH_POOL_STATE_DIR=STATE,
)
FAIL = 0


def fail(message):
    global FAIL
    FAIL = 1
    print(f"FAIL: {message}")


def drain(master, seconds):
    data = b""
    end = time.time() + seconds
    while time.time() < end:
        readable, _, _ = select.select([master], [], [], 0.05)
        if not readable:
            continue
        try:
            chunk = os.read(master, 65536)
        except OSError:
            break
        if not chunk:
            break
        data += chunk
    return data


def smoke_tui():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    process = subprocess.Popen(
        [BIN, "--tui", "--once", "--gateway", "http://127.0.0.1:9", "--name", "tui-smoke"],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=ENV,
        close_fds=True,
    )
    os.close(slave)
    out = drain(master, 0.8)
    os.write(master, b"q")
    try:
        process.wait(timeout=2.0)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
        fail("TUI did not exit after q")
    out += drain(master, 0.5)
    if b"\x1b[?1049h" not in out:
        fail("TUI did not enter the alternate screen")
    if b"\x1b[?1049l" not in out:
        fail("TUI did not leave the alternate screen")
    if b"GLYPH POOL" not in out:
        fail("TUI header not rendered")
    if b"ANN" not in out:
        fail("TUI ANN panel not rendered")
    if b"panicked" in out:
        fail("TUI panicked")
    if process.returncode != 0:
        fail(f"quit exit code {process.returncode}, expected 0")


def smoke_autoexit():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    process = subprocess.Popen(
        [BIN, "--tui", "--once", "--gateway", "http://127.0.0.1:9", "--name", "tui-auto"],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=ENV,
        close_fds=True,
    )
    os.close(slave)
    start = time.time()
    out = b""
    while time.time() - start < 7:
        out += drain(master, 0.2)
        if process.poll() is not None:
            break
    if process.poll() is None:
        process.kill()
        process.wait()
        fail("--once TUI did not auto-exit")
    if b"\x1b[?1049l" not in out:
        fail("--once TUI did not restore the terminal")
    if process.returncode != 1:
        fail(f"--once error exit {process.returncode}, expected 1")


def smoke_headless():
    process = subprocess.run(
        [BIN, "--once", "--no-tui", "--gateway", "http://127.0.0.1:9", "--name", "headless-smoke"],
        capture_output=True,
        env=ENV,
        timeout=20,
    )
    if b"\x1b[?1049h" in process.stdout:
        fail("headless output entered the alternate screen")
    if b'"event":"devices"' not in process.stdout:
        fail("headless devices JSON missing")


smoke_tui()
smoke_autoexit()
smoke_headless()
if FAIL:
    sys.exit(1)
print("ok: TUI PTY lifecycle and headless JSON")
