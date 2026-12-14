# User-Session Broker

Status: normal unlocked-desktop input and clipboard use the service broker.
The desktop workflow candidate extends it with image/file exchange, display
leases and saved administrator-input consent; installed and physical evidence
is tracked in the dated desktop workflow verification record. Lock screen, secure desktop,
UAC consent/credential screens, and other users' sessions remain unsupported.

## Problem

The MSI-owned `BoundlessService` daemon runs as LocalSystem in session 0.
Windows session isolation means it can never observe or inject interactive
desktop input, and its session-0 clipboard is isolated from the user's
clipboard. Real mouse/keyboard handoff and user-visible clipboard sync need a
process in the intended interactive user session.

## Decision

Host the broker in the existing tray process (`boundlesstray.exe`) instead of a
new helper binary:

- The tray already runs at sign-in in the intended user's interactive session
  as the allowed user, and already speaks the service control pipe.
- The service named pipe ACL (SYSTEM, Administrators, and exactly one allowed
  user SID) is the trust boundary to preserve; the broker rides it and adds no
  new socket, ACL surface, firewall rule, or transport.
- For the normal desktop, a separate helper would add installer, lifecycle, and
  packaging work without improving this security shape.

BND-NEXT-44 is the deliberate exception for ordinary elevated windows. It uses
a separate Program Files injector because that process has a different Windows
token/security shape. The existing tray broker remains concurrently responsible
for physical capture, edge lock/emergency detection, clipboard, and normal
service exchange. Only incoming injection records and held-input cleanup cross
the new narrow channel. The tray-broker lease and injector attachment are
distinct; the privileged side authenticates the actual connecting PID, token,
session, canonical MSI-owned image path, and per-launch handshake rather than
client-reported identity. A signed build additionally authenticates the trusted
image/publisher.

The LocalSystem service remains the trust, pairing, routing, layout, clipboard
sync, and network authority. The broker is deliberately dumb: capture hands,
inject hands, read clipboard, write clipboard, no policy.

### One-user dogfood exception and persistent local consent

The first elevated-input dogfood build may use an unsigned
`requireAdministrator` injector only under this bounded exception:

- the canonical MSI installs and owns the executable under
  `%ProgramFiles%\Boundless`;
- the same split-token administrator is both the configured allowed user and
  the account whose elevated applications receive input;
- the user explicitly enables the injector and Windows displays the
  expected **Unknown Publisher** UAC prompt;
- tray, CLI, and diagnostics report `unsigned dogfood`, never signed, trusted,
  UIAccess, or production-ready; and
- cancellation and automatic recovery never request elevation again. Only an
  explicit enable action without saved consent may produce a UAC prompt.

The 2026-09-06 desktop-workflow implementation extends the earlier session-only
choice into a persisted, revocable local opt-in. After an explicit launch passes
the existing same-user/session/installed-image handshake, the helper writes the
allowed user's SID as a DWORD under 64-bit
`HKLM\SOFTWARE\Boundless\AdministratorInput`. The key has an Administrators
owner and a protected DACL: SYSTEM and Administrators may modify it; ordinary
users may read it. The owner is deliberately not the approving user's SID,
because ownership would let the filtered token rewrite the DACL. A canceled
prompt or unattached helper records no consent.

On a subsequent fresh tray-broker attachment, the controller requests one
automatic resume through `AdminInputService` on the existing service pipe. The
service validates the actual caller PID, creation time, SID, interactive console
session, medium-integrity token and canonical installed tray path. The daemon
also requires that exact process incarnation to own a fresh, unpaused broker
attachment. No executable, token, session, account, or command is supplied by
the client. The service obtains the current console token with
`WTSQueryUserToken`, matches its logon LUID to the pinned tray token, validates
the linked same-user elevated token, and launches only the installed injector
using `CreateProcessAsUserW`. The child starts suspended; identity and consent
are rechecked before resume, and its guard terminates the suspended child on
rejection or unwinding. No credentials, scheduled tasks, whole-tray elevation,
or LocalSystem desktop process are involved.

The tray authenticates the service through the protected SCM configuration:
LocalSystem, own-process service, canonical installed executable and running
PID. The connected named pipe must report that exact server PID and session 0;
SCM is checked again after connection. Session 0 prevents a desktop pipe
squatter from exploiting PID reuse, without granting the ordinary user access
to the LocalSystem process or token. A read-only probe against the existing
installed service verified this connection path; direct process-token lookup
from the ordinary user was denied on the same machine.

The resumed helper retains the existing random per-launch handshake, one-lane
mutex, minimal input/release protocol, heartbeat and held-input cleanup. It
additionally stops on consent revocation, selected console-session change, or
service-process exit. Broker detachment stops the current helper while keeping
the saved choice; a fresh authorized attachment can restore it. A failed resume
does not fall back to `runas` or create repeated prompts. Explicit Disable stops
the helper and asks the authenticated service to revoke the saved choice; a
failed revocation remains visibly unavailable with the saved choice retained.

Windows Installer owns removal of the fixed 64-bit
`HKLM\SOFTWARE\Boundless\AdministratorInput` key. The input helper component
schedules this registry operation only on a full uninstall. Repair and major
upgrades preserve the saved choice. A clean installation with no opt-in can
uninstall without creating a consent key. The installed helper is used only
for administrator input and its associated consent flow.

Focused tests cover caller/session/incarnation rejection, fresh-broker and pause
gates, protected descriptor ownership, no-prompt resume selection, suspended
child cancellation/unwind cleanup, and actual named-pipe session rejection.
These do not qualify successful service-token launch, UAC, sign-out/sign-in,
upgrade/uninstall rollback, or elevated input on both PCs. Those installed and
physical checks remain required for this new persistent path.

Native contracts: [CreateProcessAsUserW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw)
defines token/process creation rights; [registry security](https://learn.microsoft.com/en-us/windows/win32/sysinfo/registry-key-security-and-access-rights)
defines key security descriptors and ownership rights.

The exception changes only whether this narrow `requireAdministrator` binary
may be used for one-user dogfood. It does not weaken the PID, token, user,
session, canonical-path, attachment, or minimal-command checks. Because an
unsigned image has no authenticated publisher, path and MSI ownership are not a
substitute for a trusted-publisher claim. Trusted Authenticode signing remains
mandatory for UIAccess and for any polished/trusted-publisher capability.

UAC consent and credential desktops, lock screen, Winlogon, other user sessions,
and standard-user-to-alternate-admin scenarios remain unsupported. The injector
must fail open to normal local control at those desktop or identity boundaries.

## Control Path

Outgoing (local physical input -> peer), service mode with broker attached:

1. Tray broker captures input with the shared `platform-windows`
   `HookInputPump` (low-level hooks + raw input, pressed-state tracking,
   pending-move coalescing, double-Ctrl escape).
2. Broker calls `ExchangeInputBroker` on the control pipe with captured events,
   cursor position, virtual-screen bounds, escape actions, and applied lock
   state.
3. The daemon's `InputBrokerRelay` queues the observations; the existing input
   runtime drains them through the same `capture_and_queue_outgoing_frames`
   path as an in-session daemon: edge-switch handoff, layout resolution,
   release-event flush on target change, per-peer outbound queue, TLS peer
   transport.

Incoming (peer frame -> local injection):

1. Peer transport routes frames through the unchanged `InputRouter`
   owner/policy checks into the pending inject queue.
2. While a fresh broker is attached, the service inject loop leaves the queue
   for the tray. When the service advertises receiver wake support at attach,
   the tray can keep one `WaitInputBrokerReady` request outstanding alongside
   its ordinary exchanges. A queued or coalesced arrival advances a generation
   scoped to this attachment. A changed generation lets the tray request its
   next exchange early. The wait carries no input, extends no lease and requires
   the same verified process incarnation and token at entry and completion.
   Pause, detach and replacement invalidate the old wait. A quiet wait expires
   after 250 ms and can be renewed independently of the ordinary poll.
   `ExchangeInputBroker` drains up to 64 frames only when no earlier
   batch is in flight, re-checks `input_injection_allowed_for_peer` per frame,
   assigns a batch ID, and retains that batch until its exact acknowledgment.
3. The broker injects frames in FIFO order with `SendInput` in the user session.
   When the user explicitly enables administrator-app control, an authenticated
   `requireAdministrator` helper owns only this final injection lane. The tray
   keeps capture, policy, routing, clipboard, and emergency unlock unelevated.
   A partial native send retains the exact uncommitted event suffix and applies
   request-side backpressure, so later frames cannot overtake it. Before any
   suffix retry, another successful exchange revalidates every retained frame's
   owner/share-input authority. Revocation latches a whole-batch cancellation
   under the same ID; the daemon repeats it across response loss until the tray
   drops its local remainder, releases any locally held keys/buttons, and
   acknowledges that ID. A batch is otherwise acknowledged only after every
   frame completes. A cancellation receipt stays pending while logical/native
   cleanup fails, including paused heartbeats. If the daemon replaces that
   batch with conservative recovery releases, only the completed recovery
   batch earns a new receipt. Unacknowledged recovery releases retain their
   dedicated lane through cooperative or reset detach.
4. The daemon assigns a random delivery epoch for its in-memory relay and
   retains an in-flight batch under the same ID across stale re-attach only
   when the transport verifies the same process incarnation (PID, creation
   time, account SID, and Windows session). The tray keeps completed receipts, partial suffix state, and the
   intended held key/button state across its supervisor sessions, but accepts
   them only when the new attach reports the same epoch. Each injected batch
   also carries the daemon's input-authorization generation. The owner, sharing
   policy, owner-transition cooldown, and generation live under one router
   lock: owner transitions, `share_input` changes, and resets advance the
   generation while holding the write lock, while held-state validation and
   batch staging read one coherent snapshot. Pending input is stamped with the
   generation that accepted it and is rejected by both injection paths if that
   generation changes, including after an owner A-to-B-to-A or policy-off/on
   cycle. A completed Down-only batch therefore cannot be restored after
   authority changes even if the same peer later reclaims ownership. Session
   failure first releases committed holds locally so input fails open. A
   partial or zero-record native release failure retains the exact uncommitted
   Up suffix and the same Windows input authority, including any synthetic Num
   Lock key-up still owed after a partial toggle. Bounded cleanup retries run
   before connecting to the daemon again and gate every restore or new payload.
   After same-epoch re-attach, the tray waits for a successful exchange to
   revalidate the retained generation, restores completed or partial holds,
   and only then resumes any returned payload suffix. A partial restore retains
   its exact uncommitted suffix and makes at most one native restore attempt per
   authorized exchange. Cancellation, authorization-generation rejection, or a
   new delivery epoch discards the restore intent. Lost receipt requests and
   request-consumed/response-lost retries remain idempotent without applying a
   payload before its holds.
   An uncertain elevated receipt never replays a possible committed prefix.
   The tray retains conservative key/button releases, the detach atomically
   discards the uncertain batch, and the daemon quarantines the affected peer
   against automatic owner claim until an explicit local sharing opt-in or
   local `ClaimInputOwner` command. A helper crash
   permits direct cleanup only after its per-user/session lane mutex disappears.
   A replacement process cannot prove any previous receipt. Before touching
   configuration or queueing peer releases, the daemon clears local lock and
   capture state. The previous capture target and exact release set survive
   queue failure and capture-stream reset, so retry cannot silently lose them.
   It then revokes incoming ownership, requires a fresh explicit
   handoff, discards pending and uncertain interactive payload, and rotates the
   delivery epoch. The daemon remembers acknowledged held keys/buttons and
   conservatively adds every possibly committed Down from the unacknowledged
   batch; an unacknowledged Up cannot prove a release. The replacement receives
   only synthesized Ups until that cleanup is acknowledged. Cleanup bypasses
   remote-owner validation only inside the relay's private release constructor;
   it cannot contain peer-supplied Downs, motion, or wheel actions. Each cleanup
   batch is capped at 256 events and retains normal exact-receipt/backpressure
   handling. No old payload is restored across the process boundary.
5. Cooperative shutdown detach carries the tray's latest completed batch ID
   and delivery epoch. Under the capture-transition lock, the daemon validates
   the broker token and epoch, acknowledges that exact batch, and only then
   returns any still-unacknowledged, non-cancelled batch to the front of the
   pending queue; a mismatched receipt fails closed and a latched cancellation
   is never resurrected. A transient exchange failure skips detach while an
   active suffix, held-state restore, or local cleanup remains. An elevated
   delivery uncertainty instead sets `reset_input_session`: detach discards the
   retained batch, releases only an affected current owner, and records bounded
   batch/frame evidence before a new handoff can be accepted. Otherwise this
   preserves the daemon owner/generation and retained ID until the same tray supervisor
   completes local cleanup, re-attaches, submits its receipt, revalidates held
   authority, and restores before resuming payload. A completed exchange with
   no recovery state may still use bounded detach cleanup.
6. The dashboard's local pause control latches pause and synchronously releases
   the active hook lock before any control-plane request. The supervisor cancels
   a stalled exchange, releases held input before detach IPC, discards retained
   payload through a session reset, and stays paused until explicit resume.
   Resume waits for the supervisor to confirm pause cleanup and an accepted
   paused exchange with no outstanding release batch. It then persists an
   explicit sharing off-to-on transition before releasing the local pause.
   A timeout leaves local input paused and permits an explicit retry.
   A failed detach never authorizes resuming the paused payload suffix.
   After that bounded cleanup, a no-hook broker session keeps clipboard service
   alive while paused, including after reconnection. Local broker protocol
   revision 7 adds a volatile `input_paused` heartbeat: it revokes input ownership
   and ordinary delivery under the existing authorization lock without writing
   configuration. This works even when saving the sharing preference fails.
   Paused replies can contain only conservative key/button releases; the tray
   validates that restriction before native application and acknowledges only
   completed cleanup. A successful local sharing off-to-on transition removes
   the automatic-claim quarantine and advances authorization, without restoring
   an owner, captured payload, or key-down suffix. Broker attachment, reconnect,
   and no-op policy writes do not provide that consent. Clipboard freshness still
   depends on broker heartbeats; clipboard activity alone never sustains input authority.

Safe reset serializes with capture and broker exchanges, revokes input ownership,
rotates the delivery epoch, clears the capture target, and wakes the input task.
Service readiness is read from the current broker attachment, so an absent or
stale broker remains discoverable as `service_session_unsupported` after reset.
Standalone reset preserves the backend owned by its running input task. Neither
path requires restarting the daemon to report its current capability. Reset
discards old payloads and receipts while preserving conservative key/button Ups
until cleanup is acknowledged; another reset cannot erase pending cleanup.

When the local injection path retains a failed frame, the FIFO head determines
the next retry deadline. Requeueing that frame before its deadline does not
notify another immediate drain. New input and ownership revocation still wake
the task independently, allowing stale work to be cancelled during backoff.

Local broker protocol revision 8 adds `observed_local_activity`: a boolean from
the local hook event batch before capture forwarding filters out local keys.
After verifying the attached process and broker token, the daemon uses this
metadata to renew anti-idle activity without receiving local key content or
granting capture authority. Paused exchanges and incoming-injection reports do
not renew local activity. Remote anti-idle pulses remain leased and never
become fresh outbound local activity, so they cannot sustain one another.

The BND-NEXT-44 candidate changes step 3 only when the user explicitly enables
administrator-app control. It remains an experimental dogfood capability until
the installed MSI, UAC, elevated Terminal/IDE, crash cleanup, and two-PC checks
are recorded.

The elevated controller owns a dedicated OS thread and a current-thread Tokio
runtime. Heartbeat, apply, and shutdown deadlines must be constructed inside
that runtime. Constructing a Tokio timer before `block_on` enters the runtime
panics on the first idle heartbeat and leaves a stale ready status after the
helper lease expires. The OS-thread regression covers completed operations and
deadline expiry without an already-entered runtime. An active elevated lane
intentionally disables direct fallback; the dashboard reports a blocked state
only when cleanup prevents input, not while elevated input is healthy.

Clipboard (service mode with broker attached):

1. The daemon clipboard runtime does not touch the session-0 clipboard. It
   exposes `clipboard_backend=broker_unavailable` until a fresh authorized
   broker is attached, then `clipboard_backend=user_session_broker`.
2. The tray clipboard worker wakes on a Windows clipboard change or on a
   daemon notification of incoming clipboard work. It checks the attached
   broker's current sharing policy with `WaitClipboardBrokerReady` before
   reading local content. The tray samples the Windows sequence counter before
   requesting permission, then checks it again under the clipboard lock before
   fetching bytes. A read authorized just before disable can finish for that
   sequence. A newer copy requires fresh permission. The first observation after
   attachment or re-enable establishes the sequence baseline. The tray keeps a
   200 ms poll for missed notifications. It submits the policy generation with each
   `ExchangeClipboardBroker` request. Toggling sharing invalidates that
   generation, including when it is switched off and back on between reads.
3. The daemon queues broker-observed local payloads through the existing
   clipboard validation, dedupe, echo suppression, replay, and peer outbound
   queue logic.
4. Remote clipboard payloads stay daemon-owned until the broker applies them.
   The daemon stages one payload in the reply, and the broker reports success
   or failure on the next exchange. Success marks the remote payload applied
   and arms echo suppression; failure requeues under the existing bounded retry
   budget.

## Fail-Closed Rules

- Broker authorization is verified server-side from the actual pipe client:
  at accept time the named-pipe server resolves the client's account SID
  (`GetNamedPipeClientProcessId` + process token), process creation time
  (`GetProcessTimes` on that process handle), and Windows session
  (`GetNamedPipeClientSessionId`) and attaches them as tonic connect info.
  Attach, exchange, and detach are gated on that verified identity only — no
  client-supplied claim exists on the wire.
- The pipe ACL admits SYSTEM and Administrators for diagnostics, but broker
  attach/exchange/detach additionally require the verified client SID to equal
  the configured allowed-user SID (the same SID that scopes the pipe ACL) and
  the verified session to be interactive (session 0 rejected). Admin-only or
  SYSTEM callers are rejected and cannot replace a live allowed-user broker.
- Unverifiable identity (missing connect info, unresolvable SID or session,
  or no configured allowed-user SID) rejects the call outright.
- Attach is rejected unless the daemon was started in service-session mode
  (`InputRuntimeMode::ServiceSessionUnsupported`); a user-session daemon owns
  capture directly and a broker would double-capture.
- Attach requires matching local broker revisions before the tray starts its
  clipboard workers or locks input. Revision 10 adds clipboard policy preflight.
  If an older daemon issues a token during a mismatched attach, the tray
  performs bounded cleanup.
- Held-input restore is separately authorized by an epoch-scoped daemon
  generation. The generation is issued with an inject batch and revalidated on
  every exchange while a key or button remains down; it is never inferred from
  a client-supplied peer identity. Owner, input-sharing policy, or reset changes
  reject the old generation and force local release without restore.
- The broker adds a per-attachment token bound to its verified process
  incarnation. Missing creation-time evidence, a stale/replaced token, or a
  different process presenting that token fails closed. A copied token cannot
  refresh the original process's input lease.
- Clipboard broker exchange uses the same attachment token and verified-client
  gate as input exchange; clipboard payload contents never authorize broker
  access.
- A broker that stops exchanging for ~3 seconds is treated as detached: backend
  mode reverts to `service_session_unsupported`, capture gates close, and
  pending inject frames fall back to the truthful unsupported-drop path.
- Keys/buttons the broker reported as held get synthetic release events on
  target change or broker loss so remote peers are not left with stuck input.
- The injector derives PID, token integrity, user SID, Windows
  session, image path, and attachment identity from the actual connection. The
  experimental unsigned exception permits only the canonical MSI-owned Program
  Files image for the same split-token administrator; it does not permit
  client-reported identity or arbitrary elevated executables.
- A signed/UIAccess build additionally requires the expected trusted
  Authenticode chain and publisher. An unsigned build must never advertise or
  negotiate UIAccess.
- The desktop workflow candidate permits automatic helper restoration only
  after an explicit local setup choice is saved under protected machine consent.
  The service verifies the current installed tray, exact fresh broker process,
  selected user and console session before launching the fixed installed helper
  with that user's linked elevated token. The request supplies no arbitrary
  executable, user, PID or command. No recovery path opens a UAC prompt.
- Disable revokes the saved choice; the helper also observes consent, selected
  session, parent and service lifetime. Uninstall removes consent and an ordinary
  major upgrade preserves it. Restoring helper availability never restores stale
  input ownership or uncertain held-state receipts; the existing conservative
  release and fresh-handoff requirements still apply.
- A canceled prompt leaves no new saved choice. Attachment loss closes the
  current helper; a later fresh attachment may restore existing consent through
  the service-owned launch path above. Automatic recovery never creates a UAC
  prompt, and a failed resume never falls back to an explicit elevation launch.

## Diagnostics

- `input_capture_backend_mode` is `user_session_broker` only while a fresh
  broker is attached; otherwise `service_session_unsupported`.
- `clipboard_runtime.backend_mode` is `direct` for a user-session daemon,
  `user_session_broker` while the service has a fresh authorized broker, and
  `broker_unavailable` while service-mode clipboard sync is degraded.
- Transport events record `input_broker_attached`, `input_broker_attach_rejected`,
  `input_broker_detached`, `input_broker_inject_dispatched`, and
  `input_broker_inject_report` (failures only). Clipboard broker diagnostics
  record rejected broker exchanges and unmatched apply reports.
- The v5.0.15 BND-NEXT-34 slice adds bounded injector capability/stage reasons
  for unavailable, rejected, wrong-session, and injection-failed states without
  retaining individual input content. The full generic telemetry story remains
  open.
- The tray Settings tab states the broker scope explicitly. The experimental
  enabled build says `unsigned dogfood` and never claims UAC-desktop,
  lock-screen, or trusted-publisher support.

## Known Limits / Follow-Ups

The pure delivery-state benchmark runs without sockets, disk writes, or native
input. It exercises 64-frame / 192-event batches through exact acknowledgment
and through uncertain-delivery release recovery:

```powershell
cargo test -p boundless-daemon broker_delivery_state_benchmark --lib -- --ignored --nocapture
```

It emits JSON with profile, iterations, and p50/p95/p99 nanoseconds. A local debug
run on 2026-09-04 (10,000 iterations each) measured p95 of 25.5 microseconds for
stage/ack and 20.0 microseconds for replacement/release recovery. These are
in-memory implementation measurements, not end-to-end input-latency budgets;
compare the same build profile and host, and retain physical latency evidence
separately.

- The tray keeps its 8 ms active / 40 ms idle poll for outgoing capture,
  heartbeat and recovery. A readiness error restores that schedule for the
  attachment. During native backpressure the tray uses the
  ordinary poll to revalidate and retry. The [local receiver-wake benchmark](../validation/receiver-wake-2026-11-30.md)
  measures the service and tray exchange. Physical two-PC timing and escape
  tests remain open.
- Input queues and delivery evidence remain in memory. Same-process transient
  recovery preserves exact receipts/suffixes; a replacement process deliberately
  loses uncertain payload and requires explicit local sharing opt-in. Hard daemon
  death also loses the conservative held-state evidence. Persisting receipts alone cannot
  atomically commit Windows input side effects and their acknowledgements.
- The supervisor runs independently of dashboard rendering on its own thread,
  but still shares the tray process lifetime. Full separation into a user-session
  engine remains future work. Hard death can lose platform-native cleanup details
  (including synthetic modifier/toggle bookkeeping); the new relay release set
  is conservative logical-input recovery, not a claim of exactly-once native
  recovery. Keys can remain held until a replacement broker reaches cleanup;
  outgoing holds depend on daemon release synthesis reaching the previous peer.
- Local fault tests cover PID reuse, lost receipts, partial sends, stale
  generations, helper uncertainty, a stalled control call during pause, and
  config-lock contention during replacement. They do not invoke host input APIs
  or substitute for physical key-up, elevated-app, and two-PC fault evidence.
- Real two-PC dogfood evidence is still required before the parity matrix rows
  can move. The implemented one-user unsigned exception does not itself prove
  BND-NEXT-44 and does not upgrade any BND-NEXT-9C secure-desktop, lock-screen,
  Winlogon, alternate-admin, or cross-session claim.
