# Wire optimization plan

Status: phases 0-4 are implemented (protocol 12.0). Phase 5 was measured and dropped.
Measurements below come from one worker's persisted event journal, exported
locally and not checked in. They are a corpus, not a benchmark; the benchmark is
`cargo bench -p loom-protocol --bench wire_codecs`, which replays the export
named by `LOOM_WIRE_CORPUS` or a synthetic corpus.

Compatibility: breaking. Loom keeps no old-client or old-worker compatibility,
and a worker already refuses an incompatible major with `unsupported_protocol`,
so this plan drops the dual-format window: one wire format at a time, and the
major version rises with it.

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

## Results

The contract is in [protocol.md](protocol.md#wire-format). "Corpus" numbers use
a later export of the same journal: 20,844 events, 28.4 MB of JSON.

### Phase 0 - delta merge and inspection trim (shipped in `8017adf`)

72.9% of the first corpus (21.2 MB to about 5.8 MB), in simulation.

### Phase 1 - envelope identity

- `protocol_version` is gone from envelopes and events; `session_id` is written
  once per session-scoped event frame. 1.98 MB (7.0%) of the corpus JSON.
- The `type`/`data` pairs were not flattened: the codec writes each of those
  keys as a 2-byte reference, so flattening would save little and change every
  type.

### Phase 2 - payload shape

| Change | Measured on the corpus |
| --- | --- |
| `ContextInspected` only on a visible change | 380 events to 165; 651 KB to 402 KB |
| Tool arguments and results previewed below `full` | tool and activity events 4.93 MB to 2.97 MB |
| Initial state carries the newest 64 activities | 780 KB to 362 KB over 6 runs |
| Capability list omitted when unchanged | up to 1.3 KB per status read |

### Phase 3 - binary encoding

Session event frames after phases 0-2, 4.45 MB as JSON:

| Codec | Smaller than JSON | Round-trips the types |
| --- | ---: | --- |
| MessagePack, named fields | 18.4% | yes |
| CBOR | 18.6% | yes |
| MessagePack, positional | - | no: skipped optional fields shift |
| `postcard` | - | no: tagged enums need a self-describing format |
| Loom frames, uncompressed | 46.5% | yes |

Named MessagePack and CBOR miss the 30% gate, so the format adds a published
string table and per-frame back-references. Encode plus decode takes 1.02x the
JSON time. The gate's size and CPU conditions are met.

The browser p95 condition was measured with production builds in headless
Chromium against a local demo worker with six completed runs, timing each
request from send to answer at the page's WebSocket:

| Client | p50 | p95 | p95, first 3 s |
| --- | ---: | ---: | ---: |
| JSON (protocol 11) | 2.6 ms | 49 ms | 50 ms |
| Binary, decoded with `rmp_serde` | 5.0 ms | 59 ms | 134 ms |
| Binary, decoded with `wire::de` | 2.7 ms | 48 ms | 49 ms |

Replayed outside the browser, the server and wire round trip were the same for
JSON and binary (p95 3.2 ms). The `rmp_serde` client regressed only in its
first seconds: the engine compiles WebAssembly functions on first use, and
`rmp_serde` repeats its whole marker parser in every message type's decoding
code (100-140 ms of compilation, against 36-45 ms for the JSON client's
decoding). `wire::de` reads the body with a non-generic token reader and keeps
only the dispatch generic; its decoding code compiles in 24-35 ms, and the
WebAssembly binary shrinks from 25.2 MB to 22.9 MB (JSON client: 21.7 MB).
Against the JSON client the bootstrapped p50 difference is +0.2 ms (95%
interval -0.4 to +0.8) and the p95 interval's upper bound is +8 ms, so the
condition is met. Encoding still uses `rmp_serde`.

### Phase 4 - per-frame compression

zstd level 1 for bodies of 4 KiB or more. On the same frames the total is 84.7%
smaller than JSON, and encode plus decode takes about 1.5x the JSON time,
spent only on large frames. Levels -1 and -5 gave up size without a clear CPU
gain.

### Phase 5 - stored journal codec (dropped)

Storing journal entries as binary frames was implemented on
`feat/482-journal-codec` and not landed. On one worker's journal of 24,576
events, frames took 6.5 MB against 7.8 MB for zlib JSON (17% smaller) and
encoded about 5x faster, but journal payloads were only about 8 MB of a 69 MB
database. The saving does not justify a schema migration that older releases
cannot open, or keeping frame format version 1 readable forever.

## Compatibility

Old-client and old-worker compatibility is explicitly dropped. The first
breaking phase raises the protocol major; a worker refuses an older client at
negotiation with `unsupported_protocol`, which already exists, and a client
refuses a worker whose major differs. Upgrading a worker therefore requires
upgrading its clients, and the release notes name the minimum client version.
No phase maintains a reader for the previous wire shape.

## Risks

- **Mixed deployments.** A worker and a client must be on the same major; a
  mismatch is refused at the handshake.
- **No fallback codec.** A defect in the encoder or decoder stops a client.
  Mitigation: the fixture corpus, the wasm decode test, the benchmark, and the
  previous release for a downgrade.
- **Debuggability.** A binary frame is not readable in a log. Mitigation:
  `loom-cli wire dump`.
- **Static table.** The table is part of format version 1; editing it without a
  new version breaks decoding. Mitigation: the fixtures fail the build.

## References

- `crates/loom-protocol/src/lib.rs` and `src/wire/`: frame and envelope codecs.
- `crates/loom-model/src/events.rs`: event shapes and the Phase 0 merge.
- `crates/loom-server/src/activity_detail.rs`: activity-detail projection and
  the Phase 0 inspection trim.
- `crates/loom-server/src/remote/subscription.rs`: push reads.
- `crates/loom-persistence/src/catalog.rs`, `schema.rs`: stored feed payloads
  and their codec column.
- `docs/protocol.md`: the contract.
- `docs/token-optimization.md`: the analogous plan for model tokens.
