# GPUI workspace architecture

The repository root is the active GPUI Cargo workspace. `cargo run` starts the
thin `yield` executable. The Radiant frontend is archived under
`reference/radiant` and is not a build dependency.

This structure takes its composition-root and domain-ownership approach from
[Rox's workspace](https://github.com/zealsprince/rox/blob/332b2579b0d72ed4b9e1ca76163e789be7c9732e/Cargo.toml)
and [architecture](https://github.com/zealsprince/rox/blob/332b2579b0d72ed4b9e1ca76163e789be7c9732e/docs/02-architecture/01-overview.md).
It adapts the idea to Yield's existing engines and current implementation;
it does not duplicate Rox's full crate inventory or incorporate its code.

## Crate ownership

| Crate | Owns | Must not own |
| --- | --- | --- |
| `yield` | Executable entrypoint, launch arguments, composition | Widgets, scanning, decoding, business rules |
| `yield-core` | Sample identities and metadata, pure folder-tree/scope projection, filtering/sorting projection, focus reconciliation, waveform viewport/region geometry, display formatting | GPUI types, filesystem calls, audio devices, databases |
| `yield-media` | Read-only folder enumeration (canonical root and relative directory inventory) and bounded waveform preparation/similar-section matching, cancellation checks | Window state, input routing, source mutation, persistent source registration |
| `yield-design` | GPUI-independent semantic theme schema, default tokens, validation, bounded import | GPUI widgets, filesystem mutation, window state |
| `yield-ui` | GPUI bootstrap, browser views and interaction, reusable text input, UI task/transport coordination | Filesystem/database authority or realtime audio processing |
| `yield-session` | App-owned source-registry and typed UI-preference commands, immutable snapshots, isolated development-profile persistence, and synchronous shutdown | Widgets, scan enumeration, source-local files, or view lifetime |
| `yield-catalog` | Bounded authoritative source audits, safe WAV display metadata, and revision-fenced snapshots in profile-owned catalog databases | Widgets, independent profile acquisition, source-local databases, audio-file mutation, or raw watcher publication |
| `yield-source-watcher` | Native root/parent watch handles, lexical event classification, and one coalesced lifecycle-fenced hint | Scanning, database access, UI publication, or audit scheduling |
| `yield-platform` | Bounded native file-drag admission and retained AppKit session lifetime | File discovery, source mutation, GPUI entities, or browser selection |
| `reson` | Existing audio engine, playback runtime, device/output processing | GPUI views |
| `yield-library` | Existing database, profile ownership, configuration and source-capability primitives | GPUI views |
| `yield-scan` | Existing persistent scanning and scan-writer mechanisms | GPUI views |
| `yield-analysis` | Existing decoding, feature extraction and similarity machinery | GPUI views |

```mermaid
flowchart TD
    Launcher[yield] --> UI[yield-ui]
    UI --> Core[yield-core]
    UI --> Media[yield-media]
    UI --> Audio[reson]
    UI --> Session[yield-session]
    Media --> Core
    Media --> Library[yield-library]
    Media --> Analysis[yield-analysis]
    UI --> Design[yield-design]
    Session --> Library
    Session --> Catalog
    Catalog[yield-catalog] --> Library
    Catalog --> Scan
    Catalog --> Watcher
    Watcher[yield-source-watcher] --> Library
    Scan[yield-scan] --> Library
```

GPUI is a UI dependency. Core projections operate on supplied data and use pure
path identities; canonicalization happens once during background scanning.
Filtering and sorting must not probe the filesystem. UI selection follows
sample identity, not the position of a row in the filtered list.

Similar-section matching belongs to `yield-media`: a retained WAV read lease,
strong source revision and exact frame anchor fence the native profile algorithm.
It samples bounded neighborhoods rather than retaining decoded PCM. The browser
owns one active scan and at most one replacement; source/play-selection changes
cancel ownership, and completion must still match the exact context and anchor.
Match painting and edit-only pointer selection remain in `yield-ui`, with
semantic fill/rail/hover colors in `yield-design`.

The platform drag foundation accepts a borrowed window handle and prepared
absolute paths. It requires the AppKit main thread, an originating-window mouse
event, and a currently held primary button. Native objects remain retained until
the session's completion callback; notification receivers do not own that lifetime.
The adapter performs no source-file probing or mutation. Browser integration is
still pending, and non-macOS targets currently return an unsupported-platform error.
The foundation passed nine tests, strict all-target Clippy, and macOS/Linux-target
checks. Independent review found a stale mouse-event admission issue, corrected by
the current-button guard. Native drag execution has not yet been exercised.

`PlaybackNavigationHistory` owns a bounded sequence of file paths and normalized
audition spans in the core crate. The browser records newly accepted playback
requests; history replay and automatic audio-output resumption do not add
entries. Back/forward navigation restores a cached registered source and its
folder projection without filesystem work on the UI thread. Playback uses the
current volume and loop preference. This navigation history is session-only;
it is separate from persistent listening statistics and undo history.

`BrowserSelection` owns explicit batch membership and the range anchor in the
core crate. The focused sample remains a separate UI concern and alone drives
waveform loading and audition. Sorting preserves selected identities; filtering
and refresh discard identities no longer visible. Plain pointer focus clears
explicit membership, while plain arrow focus preserves it. Source and folder
navigation clear batch membership. These choices remain session-only.

Gain/fade, reverse, mute, trim, crop and whole-file slide preparation belong to `yield-media`.
The service retains a source handle, validates the captured WAV revision before decoding and after encoding,
and prepares float WAV bytes in a fresh caller-owned sink. Trim removes selected
frames; crop keeps selected frames. `CropWithSilence` accepts signed frame bounds
and fills portions outside the source with silence. Other operations require bounds
within existing audio; every prepared result must contain at least one frame. The caller
sets a decoded-buffer budget for the larger of source and output, subject to a 256 MiB ceiling and runs the operation
off the UI thread. Failure requires discarding the output, including a source
revision failure after finalization. Prepared bytes confer no publication,
replacement, journal or undo authority; those remain with the durable file owner.

The current media scanner is a read-only browsing service. It returns a canonical
root and every traversed relative directory, including empty directories, so the
UI can project a complete folder tree without doing filesystem work while
rendering. `yield-session` owns only the ordered registry of accepted
canonical roots in the isolated `gpui-development` profile. It submits through
the existing library writer and never opens a source-local database or writes a
source folder. Persistent scanning, watcher, readiness, journal, and recovery
contracts remain outside this slice.

The session starts the catalog separately from the current browser projection.
It uses a clone of the session's existing writable profile
capability and retains an exclusive lease on each catalog's direct profile
child directory. Every write phase revalidates that profile and child binding.
An authoritative snapshot carries source identity, lifecycle generation, root
identity, and the exact revision shared by its manifest and directory truth.
Incomplete traversal cannot mint a complete-audit receipt. Catalog audits stop
before optional content verification, which may advance the source revision.

Directory generations are staged in bounded, revision-neutral transactions;
the final transaction activates the complete generation and records the audit
identity at the committed manifest revision. Production audit staging, aborted
staging discard, and catalog maintenance cleanup run through the retained
source writer under the catalog's lifecycle guard. Bounded directory pages
remain reads. Catalog maintenance reclaims abandoned staging and inactive
generations under its exclusive child lease.
The general scanner does not reclaim other scanners' staging generations.
Commands and completion events both have bounded admission; rejected commands
do not invalidate accepted work. Session access exposes loading, ready,
unavailable, and closed states without forwarding events through another queue.
Submission and closure share a short admission lock; polling does not wait for
catalog I/O. Catalog failure leaves the registry and preference lanes usable,
and session shutdown joins the catalog before releasing the profile guard.
Browser projections are built from catalog snapshots on background tasks. The
`yield-source-watcher` adapter captures filesystem hints for catalog-owned
scheduling. Automatic audits run only when queued commands and retained events
have drained. Changes during a scan retain a follow-up obligation; watcher
outages use bounded retries and periodic fallback audits. Each handle owns a distinct
signal, and shutdown closes callback acceptance before dropping the backend.
Callbacks retain no event paths and perform no filesystem probes or database
work. Root-only ambiguous events remain distinguishable from descendant
changes so the owner can avoid database-write feedback loops. Backend overflow
always requires authoritative reconciliation.

WAV waveforms use two buffered streaming passes: the first finds the global
mono peak and the second feeds normalized frames into bounded peak and frequency
columns. They retain the full source timeline, including silence, without
retaining PCM for the entire file. Cancellation is checked during both passes;
the UI also fences completion by selection generation. Waveform loading has no
source-write authority and shares no connection with persistent scanning.

`WaveformViewport` in the core crate owns normalized zoom, anchor preservation,
panning, and the minimum 256-frame visible span. The media preview retains the
exact frame count as a scalar. UI gestures translate visible coordinates back
into file coordinates; viewport changes never rewrite audition or history spans.
Waveform geometry caches include the viewport, and overlays clip to it. Current
zoom resamples the bounded overview; finer detail decoding remains separate.

## UI organization

The UI crate separates browser state/lifecycle, rendering, transport coordination,
and the native text-input component into modules. Only the bootstrap function
needs to be public to the executable. Do not expose all internal fields merely
to move code between modules.

Search owns text editing, selection, composition, and clipboard actions while it
has focus. Browser focus owns sample navigation and transport keys. Escape from
search returns focus to browsing. Rendering must give virtual lists definite
viewport bounds and constrain waveform drawing to its panel.

Theme ownership follows the same boundary. `yield-design` defines a complete
versioned JSON document and validates every color, font metric, and density
value without depending on GPUI. `yield-ui` stores the active theme in a
GPUI global and converts tokens at the rendering edge. Import, reload, and
reset actions run through bounded background reads; an invalid or stale result
cannot replace the last valid theme.

The canonical theme is [themes/yield.json](../themes/yield.json). A
custom theme must contain the required fields in that document and use schema
version `1`; the optional `motion` group defaults to the built-in timings for
older themes. The optional `colors.waveform_playhead` token controls the cursor
independently of the frequency layers and defaults to the pale reference color.
Open a JSON file from the gear settings panel, use `Reload` after
editing it, and use `Default` to restore the built-in palette. Unknown fields,
malformed colors, unsupported versions, oversized files, and incoherent
dimensions are rejected with an error shown in the status bar. The embedded
Ioskeley Mono font remains the default display family and is registered during
GPUI startup. Density values must also leave room for the 960×560 minimum
window, the fixed sample columns, and a short visible browser list.

Copy the canonical JSON to create a theme. Colors accept `#RRGGBB` or
`#RRGGBBAA`; dimensions use logical points. Imports must be regular UTF-8 files
no larger than 128 KiB. Font families fall back through the platform font system
when unavailable. The complete validated theme is restored from the isolated
application profile; the optional source path is reread only when the user
explicitly chooses Reload. A missing source file therefore does not erase the
restored theme.

Motion timing and deterministic envelopes belong to `yield-design`; GPUI
frame requests and drawing belong to `yield-ui`. Loading indicators must
derive from current pending work, never from the mere existence of a retained
task handle. Completion, failure, cancellation, and disabled motion must end
frame requests. Disabled motion retains a static busy cue. Hover styling must
not start a timer. Animation frames reuse waveform geometry and folder-row
projections rather than rebuilding them.

Focus feedback follows the input event and stable source/folder/sample identity,
not a virtual row index. Reconciliation, sorting, and rendering must not restart
its envelope. Scroll fades derive their targets from the laid-out viewport and
scroll range. Reversing a transition starts from its current opacity; a settled
fade must not keep requesting frames. Gradient overlays must remain inside the
list viewport and leave pointer and scroll input available to the list.

### Compact browser layout

The normal window opens at 1120×720 logical points and can shrink to 960×560.
The default theme starts with a 260-point sidebar, a 226-point waveform pane,
42 points for the toolbar, and 30 points for status. Sample rows are 22 points
high, controls are 26 points high, and the standard control gap and panel inset
are 6 and 10 points. These values describe the theme inputs. Expanded panels,
window bounds, and text scale determine the rendered space available for rows.
The waveform allocation already reserves four list rows in its height
calculation. Existing enlarged-text checks cover toolbar wrapping, the browser
columns, the status bar, and scrolling to the last settings action.

Use the sample list and waveform as the primary work area. At the minimum
window size, first reduce unused space in the default pane allocations or
between controls. Preserve user-resized preferences, the theme's default row
and control sizes, waveform controls, and resize rails. The compact target is
room for at least one more complete default sample row or a comparable gain
in Name-column width. Confirm the gain against the rendered baseline.

Keep the loaded sample, its waveform, and passive row focus distinguishable
through filtering, scrolling, and context menus. Keep source and folder
navigation and active filters reachable. Give the Name column remaining width
after required fixed columns, and preserve access to optional columns through
the existing column and scroll behavior. The toolbar should keep common
transport and search actions together, reserve the native title-bar controls,
and wrap at enlarged text sizes. Use the same spacing tokens in the sidebar,
filter controls, and toolbar wherever their roles agree.

Use the status bar for the current operation and reserve expanded details,
settings, help, and context actions for their respective panels. Keep those
panels within the viewport and allow their contents to scroll. Truncated visual
labels need their full accessible name. Avoid position-only indicators for
active modes or focus.

Measure 960×560, 1120×720, and 1440×900 at 100% and 200% text scale with the
same synthetic rows, selected sample, and panel state. Compare list viewport
height, complete visible rows, Name width, waveform area, and reachability of
transport, filters, settings, status, and menu actions. Capture matched
screenshots separately from optimized native builds with the same fixture and
window bounds. Verify browse, filter, audition, waveform editing, extraction
where enabled, and menu actions before accepting the full layout change.

#### Compact layout review

Use the same default theme, sort order, loaded sample, and closed auxiliary
panels in both runs. The geometry baseline is commit
`23c847287b7122265eacb49e725a8e60d1d62022`. The candidate with the toolbar,
status, and waveform allocation changes is
`0846436098c9e8dff81b8220353add457cff1b99`. The GPUI test-platform results were
as follows.

| Window | Text scale | Complete rows before → after | Waveform drawing height before → after |
| --- | ---: | ---: | ---: |
| 960×560 | 100% | 10 → 11 | 181 → 143 |
| 960×560 | 200% | 2 → 3 | 8 → 45 |
| 1120×720 | 100% | 17 → 17 | 181 → 181 |
| 1120×720 | 200% | 4 → 5 | 137 → 137 |
| 1440×900 | 100% | 26 → 26 | 181 → 181 |
| 1440×900 | 200% | 8 → 9 | 137 → 137 |

For each source revision, use a separate empty configuration directory and a
separate copy of the same synthetic WAV folder with at least 30 rows. Use an
optimized local build. Run from the matching clean checkout and record the
commit, Rust version, macOS build, and display scale with each screenshot set.
Set `qa_root` to the absolute path of the new directory and put its synthetic
audio in `$qa_root/samples` before running these commands.

```sh
git rev-parse HEAD
rustc --version
sw_vers
YIELD_CONFIG_HOME="$qa_root" YIELD_CONFIG_PROFILE=sandbox \
  cargo run --locked --profile release-local -p yield --bin yield -- "$qa_root/samples"
```

- [ ] Capture the minimum, default, and wide window at 100% and 200% text on
  both builds. Match the loaded sample and viewport, and check toolbar
  controls, the status action, the sample name, and waveform labels for
  clipping or overlap.
- [ ] In the candidate, browse the source tree, filter and clear the filter,
  select and audition a sample, and move a waveform selection. Open and
  dismiss a row menu while another sample is loaded.
- [ ] Drag the waveform and sidebar dividers at the minimum size. Check that
  Escape restores the previous size and a committed preference is honored
  after resizing or reopening. Check settings, help, and the status panel
  at enlarged text scale.
- [ ] Exercise waveform edit and extraction controls that are enabled for the
  fixture. Record unavailable routes separately. Repeat the review on other
  supported native platforms when the identical candidate revision is available.

Native screenshots, device playback, and hands-on acceptance are pending.

## Tempo-aware audition

### Link provider

Start with a separately run Carabiner process on the same computer as Yield.
Carabiner participates in the Link session and exposes a documented loopback
TCP interface. Yield uses only its newline-delimited `status` request and the
tempo and peer count from status messages. Use Carabiner 1.2.0 for the initial
native acceptance. The default endpoint is `127.0.0.1:17000`. The upstream
project provides downloads and build instructions for macOS, Windows, and
Linux. [Carabiner protocol and downloads](https://github.com/Deep-Symmetry/carabiner)
· [Carabiner 1.2.0](https://github.com/Deep-Symmetry/carabiner/releases/tag/v1.2.0)

Yield's package keeps the bridge external. The Ableton SDK is offered under
GPL-2.0-or-later, with Ableton directing proprietary integrators to contact
them. The Rust SDK wrapper and the independent Rust protocol implementation
also carry GPL terms. A linked SDK or a packaged bridge would need a separate
distribution and license decision. The first client uses the platform's
ordinary TCP support and keeps the dependency outside Yield's application
bundle. [Ableton SDK license](https://github.com/Ableton/link/blob/master/LICENSE.md)
· [Rust wrapper license](https://docs.rs/crate/rusty_link/0.4.6/source/README.md)
· [Rust protocol implementation license](https://github.com/anweiss/ableton-link-rs#license)

The provider starts disabled. Explicit enablement starts a bounded worker
that connects to the loopback endpoint. The worker owns the socket, status
polls, retry delay, and a monotonic observation timestamp. Limit each incoming
line to 4 KiB and validate framing, peer count, and a finite positive tempo.
Discard the snapshot after disconnection, expiry, or disablement. Use a
500 ms status poll and treat observations older than 1.5 seconds as stale.
The UI distinguishes disabled, bridge unavailable, connected with no peers,
and following a tempo. The native acceptance matrix must confirm the helper
and a real Link peer on each supported platform.

### Playback boundary

The first integration follows tempo at the next audition trigger. The
request captures a validated source BPM and a fresh target BPM from a session
with at least one peer. The selected span, mode, and tempo remain fixed for
that request, including its loop cycles. Link phase and remote transport are
outside this tempo-only contract. The ordinary playback path handles disabled
mode, an unavailable or stale provider, a session with no peers, missing
metadata, a ratio outside the supported range, or failed preparation.
Report the fallback to the UI and keep the original source available.

The first stretch worker uses the existing Reson WSOLA implementation for a
bounded, uncompressed PCM audition span. The ratio is target BPM divided by
source BPM. Admit ratios from 0.5 through 2.0 and at most eight seconds or
1,048,576 interleaved input samples, whichever is reached first. The worker
prepares immutable PCM and returns the exact source and emitted frame counts
for the playback cursor and loop. Cancellation and the preparation deadline
must be checked between synthesis blocks. Set the initial deadline to
200 ms from admission and fall back to raw playback on expiry. File access,
network access, preparation allocations, and stretch work belong off the UI
and audio callback threads.

WSOLA keeps this prototype portable and avoids a new bundled dependency.
Signalsmith Stretch is an MIT-licensed C++ candidate for later comparison if
WSOLA misses the quality or latency target. It adds a native build boundary
and defines input and output latency that a caller must account for.
Qualify pitch and duration against known tones and rhythmic loops before
claiming the worker preserves pitch for the intended material. Record
preparation latency and memory in an optimized build. The initial target is
150 ms at the 95th percentile for two-second stereo loops at 48 kHz. Listening
and real-peer timing remain native acceptance.
[Signalsmith Stretch documentation](https://signalsmith-audio.co.uk/code/stretch/)

## Work and lifecycle

The browser keeps selected relative folders, expansion sets, direct or descendant
scope, and scan results in an in-memory session registry. An app-owned
`SourceRegistryGlobal` persists only canonical roots through `yield-session`
after a scan succeeds. Restored roots receive their durable IDs and empty
session data; they do not trigger an automatic scan or audition. Forgetting a
source stages removal in the same service and keeps it hidden until the command
and durable snapshot are acknowledged. No source-local database is opened and
source folders are read without mutation. The UI schedules filesystem and decoding work off
its event thread and consumes results only if their request identity is still
current. Replacing a scan cancels the prior traversal. Playback initialization
and progress events retain their intent/request fences through module moves.
Audio processing remains in Reson; moving a control into a UI module does not
move DSP into the UI.

The source database open-role architecture lane also runs
`scripts/internal/check/check_gpui_owner_boundary.py` over production
`crates/yield-ui/src`. UI persistence must go through the typed
`SourceRegistryGlobal`, catalog, and profile-owned maintenance APIs; read-only
filesystem inspection remains available to UI presentation and admission
logic. Disposable filesystem setup inside structurally bounded `#[cfg(test)]`
modules is excluded. If fixture mutations become production work, retire the
fixture exception and route them through the owner rather than widen an
allowlist. This finite lexical tripwire rejects representative raw
SQLite/owner access and direct filesystem mutations; it does not resolve Rust
aliases beyond direct `std::fs` paths, `use std::fs` module aliases, and
single or grouped imported filesystem mutators, including `as` aliases. It
detects bounded `OpenOptions::new()` chains that enable `write`, `append`,
`create`, `create_new`, or `truncate` with literal `true`. It does not resolve
crate re-exports, arbitrary local aliases, macro expansions, dynamically
computed builder flags, or runtime authority. It grants no runtime authority.
Disposable cache maintenance must use a captured disposable-cache namespace
and profile identity, with conflict checks; if its target becomes authoritative
sample, journal, or artifact data, or an arbitrary path, retire and re-review
that route through its owning service.

Known source IDs activate the session-owned catalog. The browser registers only
the active source lifecycle, applies cached and audited snapshots through a
cancellable background projection, and retires old registrations on switching.
Snapshot projection never reopens file paths: membership and directories come
from the authoritative snapshot, and optional duration/sample-rate fields come
from bounded descriptor-checked WAV headers in the catalog worker. The existing
source-service timer drains bounded catalog events while work is pending.
Failures retain the last coherent rows. Profile-owned catalog children remain
leased until the session has closed catalog admission and joined its worker.

Audition output routing is split between the UI and the existing Reson output
boundary. `yield-session` stores only the optional host, device, sample
rate, and buffer request in its typed preference stream; it does not enumerate
hardware or open an audio stream. `yield-ui` discovers choices off the UI
thread and opens `AudioPlayer::from_config` through a single-flight,
generation-fenced task. A resolved Reson output, including fallback and the
actual buffer size, is shown separately from the requested settings. Passive
preference snapshots update the request for the next audition; an explicit
choice reopens the runtime and resumes the still-current audition only after a
successful open. View destruction cancels UI tasks, while runtime shutdown
remains nonblocking.

New persistent workflows must acquire the existing profile/source authorities
before admitting durable work. Development defaults must remain separate from
the live Yield profile. The current source registry uses only the isolated
`gpui-development` profile and writes no source-local metadata or audio files.
Theme, motion, autoplay, and loop preferences use the session's separate typed
preference stream in that profile; sample selection and scan projections remain
session-only.

The source-registry service is application-owned and separate from view lifetime.
GPUI 0.2.2 allows only 100 ms for quit-observer futures, which is not a durable
writer-drain guarantee. The service closes admission and joins its owner
synchronously in the quit callback before returning a ready future; SQLite work
stays on the owner thread. This termination-only wait is not placed in ordinary
view destruction or render paths. Release profile guards only after accepted
commands have drained and database connections have closed. An asynchronous quit
future alone does not satisfy this ordering.

## Live playmark timing contract

Interactive duration editing uses live retargeting that must carry an immutable complete target (selection span, loop mode and metronome
configuration), a monotonic target generation, and the playback identity, path,
waveform generation, playback epoch and output generation that admitted it.
Normalized preparation analyzes the captured target span. Completion checks that
anchor and latest target generation; equality with the formerly accepted span is
not a freshness check, because an earlier retarget can be acknowledged while a
newer target is still preparing. Never reconstruct a prepared target from mutable
selection or accepted playback state.

Runtime request identities remain separate from desired target generations.
Acknowledgements may update confirmed state, but an older response cannot clear
or replace a newer desired target. Confirmation requires configured source-frame
bounds, loop mode and metronome state, together with identity/generation fences.
Later progress must expose the same configuration and the last successfully
applied retarget request ID because a disposable retarget response may be lost.
The returned frame denominator belongs to the configured playback plan; it is
not a promise of exact underlying WAV length. Confirm using that persistent
request identity and valid returned frame bounds, without duplicating the
runtime's floating-point quantization in the UI. Output resume captures the newest valid desired target,
then an admitted runtime target, then confirmed state, retaining current volume.

Duration edits preserve the authoritative current frame when it lies inside
the new span before the native end guard (one percent of the plan denominator);
otherwise they seek to its start. Resolve that policy in the runtime
at dispatch, including missing or nonfinite progress, rather than using the UI
cursor. This contract applies to one-shot and looped playback. Invalid or unchanged
editor drafts do not submit transport changes.

## Playhead timing contract

The playhead shows what is being heard. Each output callback publishes when its
buffer finishes playing, using the latency reported by the audio backend, and the
playback runtime combines that with the frames rendered from the active source,
less any silence substituted while the decoder was behind. Progress snapshots
carry the result as `PlaybackPosition`: a position, its time, and its speed. The
browser evaluates it for every drawn frame, so the 80 ms progress poll corrects the
playhead but does not pace or delay it. Extrapolation stops after 400 ms without a
new snapshot, and at the span end unless playback loops.

`PlaybackRuntimeProgress::progress` is the position already handed to the device.
Retargets continue from it; it leads the playhead by the queued output. A source is
active from admission, before its first callback. Until its audio is audible the
playhead holds at the start and the monitor polls every 8 ms.

The app opens the output device once settings are loaded, because waking an idle
device on the first play can take seconds. Backends that omit device latency, such
as Bluetooth headphones through cpal's CoreAudio host, still play later than drawn.

## Played-range observation contract

The played-range rail records observed progress for the currently loaded sample,
not requested playback or cursor interpolation. Admission requires matching
selected and accepted playback ownership and valid configured source-plan bounds.
New playback or a changed configured span resets the progress anchor so a seek
cannot bridge unheard audio. Forward progress records its traversed interval;
a loop wrap splits at the confirmed span boundaries. Non-loop backward movement
and invalid progress add nothing. Stop preserves accumulated ranges and clears
the anchor; it never synthesizes a fill through the span end.

The core history merges touching/overlapping intervals within the native 1e-6
tolerance. Rendering uses a cheap shared snapshot and viewport clipping, with a
four-pixel passive bottom rail in the existing played-waveform theme color.
No independent animation or media decoding task is needed. Actual waveform
invalidation clears ownership and history; preserving observations across a
reload or destructive transform requires explicit source revision/transform
identity and must not be inferred from an unchanged path.

## Development

```sh
cargo run -- /path/to/samples
cargo check --locked -p yield
cargo test --locked -p yield-core -p yield-design -p yield-media -p yield-ui -p yield
./scripts/build-gpui-macos.sh
```

The macOS script creates an ad-hoc-signed development `.app` under Cargo's
ignored target directory. It is not a notarized distribution build. The parity
register in `GPUI_MIGRATION.md` remains the feature-completion authority.
