# Wire optimization plan

Status: plan. Phase 0 shipped in `8017adf`; phases 1-5 are not started.
Measurements below come from one worker's persisted event journal (20,286
events, 21.2 MB of decompressed JSON) recorded before Phase 0, and from a
simulation of Phase 0 over the same rows. They are a corpus, not a benchmark:
Phase 3 has to produce the benchmark before the encoding changes.

Compatibility: breaking. Loom keeps no old-client or old-worker compatibility,
and a worker already refuses an incompatible major with `unsupported_protocol`,
so this plan drops the dual-format window: one wire format at a time, and the
major version rises with it.

## Summary

- Two event families dominate the wire and the journal: per-delta text events
  and per-step context inspections. Phase 0 already removed most of both.
- What remains is mostly structure: identical envelope fields on every event,
  a nested JSON shape with per-event type tags, and payloads a reader rarely
  renders (tool arguments and results, capability lists, activity histories).
- A binary encoding is worth doing, but it should follow the structural
  reductions, not replace them: encoding a redundant field still costs bytes,
  just fewer. Phase 1 and Phase 2 shrink the payload that Phase 3 encodes.
- The codec belongs behind the transport boundary, but not behind a
  compatibility window: the binary migration is a breaking major change, so the
  JSON shape may change freely on the way, the new format can be compact from
  the start, and no reader has to decode both.

## Method

- Decoded every `feed_events.payload` (zlib, codec 1) as JSON and recorded its
  length, family, and per-family totals.
- Replayed the deltas and context inspections through the Phase 0 rules and
  re-serialized with the same JSON writer to estimate the saving.
- Shares are of the 21.2 MB total; wire frames add one response envelope per
  read, which the numbers below do not include.

## Where the bytes go

| Family | Events | Bytes | Share | Note |
| --- | ---: | ---: | ---: | --- |
| `assistant_message_delta` | 5,645 | 1.63 MB | 7.7% | ~288 B per event for ~14 B of text |
| `reasoning_delta` | 9,329 | 2.58 MB | 12.2% | ~276 B per event for ~9 B of text |
| `context_inspected` | 303 | 11.93 MB | 56.4% | ~37 KiB per step; 857 items in the largest |
| `activity_recorded` | 1,187 | 2.06 MB | 9.7% | full tool arguments and results at `activity` detail |
| `tool_call_requested` | 282 | 0.48 MB | 2.3% | duplicates the activity's call |
| `run_usage_updated` | 402 | 0.19 MB | 0.9% | per step |
| everything else | 3,138 | 2.29 MB | 10.8% | state changes, steps, notices |

Two costs sit inside every row: the envelope repeats `protocol_version`
(~44 B) and `session_id` (~50 B) on all 20,286 events, about 1.9 MB or 9% of the
total, and the JSON shape adds a `type`/`data` pair per level.

## Sequencing

### Phase 0 - shipped

- A session events read merges adjacent text and reasoning deltas of one
  message into one event, capped at 16 KiB. 18.6% fewer streamed bytes on the
  corpus, with 14,638 of its 14,974 delta events folded into the event before
  them.
- A live `ContextInspected` event keeps totals, budget and the compaction note
  below `full` detail and drops the item list. 96% fewer bytes for that family,
  about half of the whole journal.

After Phase 0 the corpus would carry about 5.8 MB instead of 21.2 MB (-72.9%),
with the same typed content for every client that applies it.

### Phase 1 - envelope identity, no codec change

- Carry `protocol_version` once per frame (or once per connection after
  negotiation) instead of per event and per response; decode a missing value as
  the negotiated version.
- Carry `session_id` once on a session-scoped events frame; keep it per event
  only in the workspace feed, where entries mix sessions.
- Drop empty optional fields that are already skipped and audit the rest for
  the same treatment.
- Estimated saving: about 1.9 MB of 5.8 MB, roughly 9% of the original corpus.
- Compatibility: breaking. The protocol major rises with this phase, and no
  reader keeps a fallback for the old shape. That also frees the frame to drop
  `protocol_version` entirely once negotiation has fixed it, and to flatten the
  nested `type`/`data` pairs where that is smaller.

### Phase 2 - payload shape, no codec change

- `GetAgentSessionInitialState` ships every activity of the active run (about
  1.7 KiB each) on every session open. Page activities the way messages are
  paged, or let the client rebuild them from the retained events.
- At `activity` detail, tool arguments and results are sent although the
  default view shows a collapsed line; fetch them per activity when the reader
  expands it.
- `WorkerNodeStatus.capabilities` is a fixed list resent with every status
  read; send a digest and resend the list when it changes.
- Emit `ContextInspected` only when the totals move by a visible step or a
  compaction happens, and leave the rest to `InspectAgentContext`.
- Each item stands alone and can ship in any order; none changes the codec.
  With the breaking change accepted, they can land in the same major as
  Phase 1 and Phase 3, and no field has to be kept for an older reader.

### Phase 3 - binary encoding

Goal: fewer bytes and less encode/decode CPU for the same typed messages,
without changing request ids, event sequences, paging, error codes, capability
strings, or the in-process API.

1. **Codec boundary.** `loom-protocol` already funnels every frame through
   `encode_client_frame`, `decode_client_frame`, `encode_server_frame`,
   `decode_server_frame`, `encode_request`, `encode_response` and
   `encode_event`. Add a `WireCodec` beside them and make the transport pass it
   through; no call site changes shape.
2. **Negotiation.** A WebSocket client lists the binary subprotocol next to
   its `loom.bearer.<token>` entry; the server picks it, so the first frame is
   already binary. A client that does not announce it is refused with
   `unsupported_protocol`, exactly as an incompatible major is refused today.
   There is no dual-encoding window and no JSON fallback on the wire.
3. **Format choice, measured not assumed.** Compare MessagePack
   (`rmp-serde`), CBOR (`ciborium`) and a schema codec such as `postcard` on the
   recorded corpus. Without an old-reader constraint, the compact forms are
   eligible from the start: integer keys or positional fields, a published
   schema, and a format version in the frame. Prefer the smallest encoding that
   still decodes with bounded allocation and has a maintained Rust
   implementation; self-describing field names are optional, not required.
4. **What stays text.** `loom-cli` output, logs, and the stored
   `feed_events` payloads (Phase 5). A captured frame is rendered as JSON by a
   `loom-cli wire dump` for debugging; the wire itself has no JSON mode, so
   there is no second decoder to keep correct.
5. **Binary safety.** Send binary frames as WebSocket binary messages, never
   base64 inside JSON. Keep the 4 MiB frame limit on the decoded bytes on both
   sides. Browser clients need an `ArrayBuffer` path in `loom-ui/src/browser.rs`
   and a decode test in the `browser-entry` job.
6. **Conformance.** A recorded typed corpus round-trips through the codec, and
   a checked-in fixture set fails the build when a schema change alters the
   encoding of an existing event. Both live in `loom-protocol` tests.
7. **Gate.** The encoding ships only after: at least 30% fewer wire bytes on
   the corpus than post-Phase-2 JSON, encode+decode CPU within 1.2x of JSON on
   the same corpus, no p95 latency regression in a live browser session, and
   both first-party clients updated and passing their protocol tests in the
   same release. With no fallback format left working, the gate is the only
   protection.

### Phase 4 - per-frame compression

- The WebSocket stack in use does not offer permessage-deflate, so compression
  is a frame-level decision: zstd for payloads above a threshold that are known
  to be compressible (transcript pages, event batches), never for
  already-compressed content.
- Only pursue this if Phase 3's measured gain leaves large frames worth
  compressing; a binary encoding usually makes it marginal for small events.

### Phase 5 - stored journal codec

- `feed_events.payload_codec` already distinguishes raw from zlib JSON. A
  binary payload would be a new codec value with its own migration, decided
  independently of the wire: a worker may serve binary while storing JSON.
- Revisit after the wire codec has run in production, so the stored form
  inherits a codec that is already proven by the conformance corpus.

## Compatibility

Old-client and old-worker compatibility is explicitly dropped. The first
breaking phase raises the protocol major; a worker refuses an older client at
negotiation with `unsupported_protocol`, which already exists, and a client
refuses a worker whose major differs. Upgrading a worker therefore requires
upgrading its clients, and the release notes name the minimum client version.
No phase maintains a reader for the previous wire shape.

## Acceptance criteria

- Phase 1 and Phase 2 each ship behind tests that show the same typed content
  before and after, with the measured saving recorded in the commit message.
- Phase 3 ships with a benchmark binary under `cargo bench -p loom-protocol`
  that replays the corpus through every candidate codec; CI compiles it but
  does not run it, matching the other benchmarks.
- The major bump lands with the first breaking phase, and `docs/protocol.md`
  records the new version and what it changed.
- No phase changes what a client can observe beyond the encoding: the same
  events, the same cursors, the same errors, and the same capabilities.

## Risks

- **Mixed deployments.** A worker and a client must ship together; a major bump
  turns a mismatch into an explicit refusal instead of a decode failure.
  Mitigation: bump with the first breaking phase and state the minimum client
  version in the release notes.
- **No fallback codec.** A defect in the only encoder or decoder stops a
  client, with no JSON path to fall back to. Mitigation: the fixture corpus,
  the benchmark, and the previous release's binary kept available for a
  downgrade.
- **Debuggability.** A binary frame is not readable in a log. Mitigation: the
  `wire dump` command and captured fixtures.
- **Browser support.** A binary path in wasm needs its own test in the
  `browser-entry` job.
- **Paying for structure twice.** Encoding before Phase 1 and Phase 2 would
  spend effort compressing redundancy. The order above avoids that.

## References

- `crates/loom-protocol/src/lib.rs`: frame and envelope codecs, protocol
  version, frame limits.
- `crates/loom-model/src/events.rs`: event shapes and the Phase 0 merge.
- `crates/loom-server/src/activity_detail.rs`: activity-detail projection and
  the Phase 0 inspection trim.
- `crates/loom-server/src/remote/subscription.rs`: push reads.
- `crates/loom-persistence/src/catalog.rs`, `schema.rs`: stored feed payloads
  and their codec column.
- `docs/protocol.md`: the contract this plan keeps.
- `docs/token-optimization.md`: the analogous plan for model tokens.
