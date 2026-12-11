# Runtime output

The miner has one presentation mode: timestamped, line-oriented output on
stdout. There is no terminal UI, alternate screen, cursor positioning, or
keyboard handling. The output is safe to pipe to systemd, Docker, `screen`,
`tmux`, or a log collector.

## Streams

| Stream | Contents |
| --- | --- |
| stdout | Startup banner, connection/session/job/share events, errors, and a 30-second summary |
| stderr | Fatal startup errors and the typed CLI error code |
| `$HOME/.local/state/glyph-pool/miner.log` | Bounded internal event log emitted by the mining runtime |
| `$HOME/.local/state/glyph-pool/gpu-worker-<n>.log` | Output from each supervised GPU worker |

A GPU rig runs one worker per GPU. The parent process owns the first GPU and
prints the shared lifecycle; each worker writes its own log so one noisy device
does not bury the others.

## Format

Every line starts with `HH:MM:SS` UTC:

```text
21:37:11 INFO connection=connecting reconnecting=false
21:37:11 INFO session=01M... rtt=142ms
21:37:12 INFO job=01M... epoch=243 deadline=21:42:00 parent_score=4107
21:37:12 INFO worker=Running attempts=512 candidates=1 rate=51.2 H/s
21:37:18 INFO shares accepted=1 rejected=0 stale=0 pending=0 duplicates=0 dropped=0
21:37:42 SUMMARY conn=ready job=01M... epoch=243 rate=51.2 H/s attempts=1024 candidates=2 accepted=1 rejected=0 stale=0 pending=0 rtt=142ms
21:37:42 DEVICE id=gpu0 kind=gpu rate=51.2 H/s model=NVIDIA GeForce RTX 3090 util=100% temp=64C power=165W fan=61% core=1500MHz mem=9501MHz vram=3120/24576MB
```

Events are emitted only when their fields change. The summary and device rows
repeat every 30 seconds so the log stays useful when nothing changes.

## Stop behavior

`SIGINT` and `SIGTERM` set the stop flag. The runtime stops producing shares,
flushes pending submissions, closes GPP/1, stops the scorer, and prints
`INFO miner stopping`. A GPU worker that exits is respawned with a five-second
backoff while the parent is alive; a crash loop cannot fork-bomb the rig.
