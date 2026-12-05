# Test suite decisions

Answers to the open questions from Stream 1 (strategy and case catalog). Decided 2026-12-02.

| # | Question | Decision | Consequence |
|---|----------|----------|-------------|
| 1 | System-audio tap also captures audio played into BlackHole for the mic | No product test hook. E2E asserts which stream is louder and which stream's content dominates the transcript. | Fixtures need clearly distinct mic and system content (different voice and script). Keeps product code untouched. |
| 2 | UI checks in E2E without a macOS WebDriver | Use the approach Stream 2 picked (see HARNESS.md). | Approved by user as "ok", pending the HARNESS.md write-up. |
| 3 | Injecting `teams-meeting-*` events | Skipped for now. | All `MTG-*-E-*` Teams cases are deferred. Their U and I cases stay. |
| 4 | DOM test dependencies (testing-library, happy-dom) | Yes, as devDependencies, installed in the implementation phase and not before. | `UI-*-U-*` cases can render components under `bun test`. |
| 5 | Screen-recording permission denied | The app shows a UI banner that blocks the related functionality (system-audio recording). | New product requirement, not implemented yet. Needs its own case (`SYS-PERM-*`) and a small product change. |
| 6 | Teams detection default | On. | Product fix needed: DB column default is 0 while the repository returns true when no row exists. Align the column default to 1 via a new migration. Case DB-MIG-I-004 asserts the aligned behaviour. |
| 7 | Small product extractions to make code testable | Approved, limited to behaviour-preserving extractions. Each is a separate small commit so it can be reviewed alone. | Done during the implementation phase, never mixed with test additions. |

## Product changes this implies (not part of the test suite itself)
- Screen-recording-denied banner (#5).
- Migration aligning the Teams default (#6).
- Possible fix for `flush_remaining_audio` hard-coding the Microphone source (`pipeline.rs:959`, DIA-ATTR-I-004), found by Stream 1. It is a bug fix, so it should be reviewed on its own.
