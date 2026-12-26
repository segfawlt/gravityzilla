# Peer Sessions & Triage Rules (`agy-ctl`)

- Call `peer_sessions_list` and `peer_session_get` only on demand when coordinating with other active sessions; never poll them in loops.
- `peer_sessions_list` excludes archived sessions and excludes self by default (`include_self: false`); use `peer_session_get` for dirty files and full margin details.
- For `session_triage_set` (requires `organizer_triage` scope), always pass the latest `expected_triage_rev` from a fresh read.
- On a `409` conflict from `session_triage_set`, re-read the target session with `peer_session_get`, reconcile state, and retry once with the updated `triage_rev`.
