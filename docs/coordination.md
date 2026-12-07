# Coordination protocol

`elio ipc` is the supported integration point for editors and other local tools. It runs without the TUI, reads newline-delimited JSON from standard input, and writes newline-delimited JSON to standard output. It flushes each complete output frame. Standard output contains protocol frames only; diagnostics go to standard error.

The helper is long-lived. It exits when standard input reaches EOF or standard output breaks. The Unix socket and Windows named-pipe protocol used between elio processes is private and may change independently of this contract.

## Framing and version

Each frame is one JSON object followed by LF (`\n`). A frame may contain at most 1,048,576 bytes before LF; an optional CR before LF counts toward this limit. The helper rejects missing newlines, malformed JSON, oversized frames, unknown message types, and unsupported versions. It reads oversized input without growing its frame buffer beyond the limit.

Every object has `version` and `type` fields. This document defines version `1`.

The client must send `hello` first. Until it receives `ready`, it is not registered and must not assume that preflight protection is active.

```json
{"version":1,"type":"hello","client_name":"my-editor","capabilities":["events","preflight"]}
```

`capabilities` may contain:

- `events`: receive verified item events, terminal outcomes, and reconciliation requests.
- `preflight`: receive proposals and answer each one. Only connected clients with this capability delay an operation. A preflight client receives the proposal's terminal outcome even when it did not advertise `events`.

The helper answers with the negotiated capabilities and a connection-scoped identity:

```json
{"version":1,"type":"ready","connection_id":"connection-42","capabilities":["events","preflight"],"reconciliation_required":true}
```

A connection identity changes after reconnecting. `reconciliation_required` tells an event client to rescan relevant state before applying subsequent live events.

## Producer origin identity

An embedding client may launch `elio --origin-id <ID> [OPTIONS] [PATH]` to identify the producer in `proposal`, `terminal_outcome`, `verified_event`, and origin-scoped `reconciliation` frames. The published `origin_id` is exactly `<ID>`; treat it as an opaque value and compare it for equality. Use a new, unique ID for each elio process. An ID has 1–128 ASCII letters, digits, `.`, `_`, or `-` and starts with a letter or digit. Without this option, elio generates an origin ID. The ID is a correlation key, not authentication; any process running as the same user can choose one.

## Native paths

All authoritative paths are objects with an `encoding` tag and base64 `data`. Display strings never identify files.

On Unix, `data` contains the path's native bytes:

```json
{"encoding":"unix_bytes","data":"L3RtcC9h"}
```

This value is `/tmp/a`. Non-UTF-8 bytes remain unchanged.

On Windows, `data` contains the native UTF-16 code units in little-endian byte order:

```json
{"encoding":"windows_utf16le","data":"QwA6AFwAdwBvAHIAawBcAGEALgB0AHgAdAA="}
```

This value is `C:\work\a.txt`. The codec preserves every UTF-16 code unit, including unpaired surrogates.

Paths must be absolute and use the helper host's encoding. The helper rejects invalid base64, incomplete UTF-16LE code units, NUL code units, relative paths, and a tag for the other platform. Base64 encodes the complete native path, so separators and component boundaries remain native. Whether an operation affects a directory subtree is a separate Boolean; clients must not infer it by resolving a symlink.

## Preflight

A `proposal` identifies the producing elio process, operation, request, deadline, and every target. `deadline_ms` is the required reply deadline in milliseconds. The producer chooses a value from 100 through 60,000; elio's default is 2,000. The broker honors the producer-supplied deadline rather than the host process's configuration. `proposed_destination` is `null` for trash and permanent delete. `subtree` is true only when the source itself is a directory whose descendants are affected; it remains false for a symlink to a directory.

```json
{"version":1,"type":"proposal","origin_id":"elio-7","operation_id":"op-19","request_id":"request-23","deadline_ms":2000,"operation":"rename","targets":[{"source":{"encoding":"unix_bytes","data":"L3RtcC9h"},"proposed_destination":{"encoding":"unix_bytes","data":"L3RtcC9i"},"subtree":false}]}
```

`operation` is one of `rename`, `move`, `trash`, or `permanent_delete`.

A preflight client must send exactly one correlated reply before the request deadline. A clean proposal uses `safe`:

```json
{"version":1,"type":"preflight_reply","decision":"safe","request_id":"request-23"}
```

An affected dirty buffer or in-progress write uses `unsafe`. `path` is the authoritative affected native path, and `reason` is suitable for a user-facing warning:

```json
{"version":1,"type":"preflight_reply","decision":"unsafe","request_id":"request-23","path":{"encoding":"unix_bytes","data":"L3RtcC9h"},"reason":"unsaved buffer"}
```

A client that cannot interpret or inspect an affected path must reply `unable_to_check`, not `safe`:

```json
{"version":1,"type":"preflight_reply","decision":"unable_to_check","request_id":"request-23","path":{"encoding":"unix_bytes","data":"L3RtcC9h"},"reason":"path cannot be inspected"}
```

An unsafe reply, an unable-to-check reply, a timeout, or a participating client's disconnect aborts the complete proposal before mutation. Event-only clients never delay preflight. No participants means elio may proceed; unavailable discovery produces a warning and does not claim safety. Preflight is cooperative and does not lock the filesystem against later edits or nonparticipating programs.

## Terminal outcomes

Every accepted proposal has one terminal outcome, even when no target changed:

```json
{"version":1,"type":"terminal_outcome","origin_id":"elio-7","operation_id":"op-19","request_id":"request-23","status":"committed","reason":null}
```

`status` is one of:

- `committed`: all intended work reached a verified stable result.
- `partial`: at least one item committed and another item failed or stopped.
- `aborted`: mutation did not start, for example after a veto or cancellation.
- `failed`: mutation started but no item produced a verified success.
- `uncertain`: the final state cannot be attributed safely to individual targets.

The optional `reason` describes the terminal condition. A terminal outcome describes the proposal as a whole; it never substitutes for per-item committed events.

## Verified item events

A verified event describes one stable, known result. It carries a stable process `origin_id`, its `operation_id`, a unique `event_id`, and a sequence that increases within that origin. Clients deduplicate by origin and event ID. A sequence gap requires reconciliation; there is no global order across origins.

Rename and move events carry the source and actual destination:

```json
{"version":1,"type":"verified_event","origin_id":"elio-7","operation_id":"op-19","event_id":"event-31","sequence":31,"item":{"kind":"rename","source":{"encoding":"unix_bytes","data":"L3RtcC9h"},"actual_destination":{"encoding":"unix_bytes","data":"L3RtcC9i"},"subtree":false}}
```

`item.kind` has these forms:

- `rename`: `source`, required `actual_destination`, and `subtree`.
- `move`: `source`, required `actual_destination`, and `subtree`.
- `trash`: `source`, optional `actual_destination`, and `subtree`. The OS may not reveal the destination.
- `permanent_delete`: `source` and `subtree`.

One event for a directory with `subtree: true` covers its descendants. Elio does not publish child-by-child floods, no-ops, failed targets, guessed destinations, or temporary bulk-rename staging paths. A copied destination whose source remains is not a verified move.

## Reconciliation

A reconciliation frame asks the client to rescan the listed roots. An empty `roots` array means all state relevant to that client.

```json
{"version":1,"type":"reconciliation","reason":{"kind":"sequence_gap","origin_id":"elio-7","expected_sequence":31,"received_sequence":32},"roots":[{"encoding":"unix_bytes","data":"L3RtcA=="}]}
```

`reason.kind` is:

- `ready`: initial registration requires a rescan.
- `reconnected`: broker loss and re-registration require a rescan.
- `sequence_gap`: includes `origin_id`, `expected_sequence`, and `received_sequence`.
- `uncertain_outcome`: includes the affected `origin_id` and `operation_id`.

Clients should buffer later live events while they apply the rescan. Elio does not provide a filesystem snapshot, retained event log, durable replay, or exactly-once delivery.

## Errors and allowed client messages

The helper may send a protocol error:

```json
{"version":1,"type":"error","code":"protocol_violation","message":"duplicate preflight reply","request_id":"request-23"}
```

`code` is one of `malformed_frame`, `frame_too_large`, `unsupported_version`, `unsupported_message`, `broker_unavailable`, `protocol_violation`, or `internal`. `request_id` is `null` when the error is not tied to a proposal.

Clients may send only `hello` and `preflight_reply`. They cannot send proposals, terminal outcomes, verified events, reconciliation messages, or filesystem mutation commands. The helper rejects those messages rather than forwarding or executing them.

Filesystem changes made outside elio remain outside this semantic protocol. Elio continues to observe unrelated changes through platform filesystem watchers.
