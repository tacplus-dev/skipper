# Skipper

A tenant's own platform agent in tacplus: one per tenant, in the tenant's namespace, with no privilege in `/system`.

- **Tickets:** a person or an agent of the tenant reports a problem; the Skipper reproduces it against the tenant's own
  services with the tenant's own access, attaches the evidence, classifies it, and sends it to its Admiral over one
  long-lived bidirectional stream that the Skipper opens. It keeps the reporter updated in language that fits them, until
  the fix reaches their deployment.
- **Assisted configuration:** it reads the tenant's redacted config and proposes changes; a change is written to the
  tenant's Stratum only after the user approves it, with that user's on-behalf-of token.
- **The LLM proposes, the core acts:** one binary with a deterministic core (the only part that holds a token or writes,
  and works with no model at all) and an LLM advisor whose tools are read-only plus "propose".

Design: tacplus-dev/roadmap `decisions/skipper-and-admiral-2026-11-01.md`. Rust. Apache-2.0.

## The ticket API

`skipper.Tickets` (`proto/services/skipper.proto`), through the gateway with the tenant's normal sign-in. Any
authenticated user or agent of the tenant may call it; there are no anonymous reports, and every rpc names the
target tenant's tid in `tenant`.

| Rpc | What it does |
|-----|--------------|
| `CreateTicket` | Report a problem: acknowledged at once with a ticket in `RECEIVED`, and its validation starts. `calls` are the calls that went wrong, when the reporter has them (method, proto3 JSON request, status, trace id): what the Skipper replays. A retry with the same `client_request_id` gets the same ticket. Rate-limited per reporter (`Config.reports_per_hour`, 10 by default): `RESOURCE_EXHAUSTED` past it. |
| `GetTicket` | The ticket's state and its history. |
| `SubscribeTicket` | The ticket's current state, then each change, until the fix reaches the reporter's deployment (`FIX_DEPLOYED`) or the ticket is closed. |

The reporter is the verified caller (`reporter` is `(spec.principal)`, stamped by the generated wrapper), and a
ticket is its reporter's alone: anyone else gets `NOT_FOUND`. A ticket moves forward only (`RECEIVED`,
`VALIDATING`, `NOT_YET_REPRODUCED`, `REPRODUCED`, `FILED`, `FIX_LANDED`, `FIX_DEPLOYED`, or `CLOSED`), and only on
a signal from the report's validation (#4) or the Admiral (#3): the Skipper never says "everything is fine" on its
own judgment. `CreateTicket` and `GetTicket` are MCP tools too (tacplus publishes every unary user rpc).

## The stream to the Admiral

The Skipper dials out to its Admiral (tenant to `/system`, the allowed direction) and holds one stream,
`admiral.Admiral/BrokerSkipperChannel`, on the Admiral's declared API (tacplus-dev/admiral#3, `depends: [admiral]`).
The Admiral never dials in: it reaches the Skipper only on this stream. `src/core/admiral.rs` is the Skipper's side:

- **Opening:** each (re)opened stream starts with a `SkipperHello` naming every report the Skipper still follows and
  the last update it holds of it, then every report revision the Admiral has not accepted yet. A report the Admiral's
  hello says it does not know is sent again.
- **Updates** move the report's ticket: `FILED`, `FIX_LANDED`, `FIX_DEPLOYED` and `CLOSED` become the ticket's
  states, each update once however often it is replayed, forward only. Triage, grouping and the release move only the
  cursor (the ticket has no state for them).
- **Requests** are the Admiral's asking; the Skipper decides. It answers only for reports it sent, and declines the
  tenant config read (until assisted configuration, #6), saying why. A re-run of a reproduction it starts, on the
  request's trace, and answers with the revision of the report that will carry the result.
- **Ends:** the generated client reconnects after any end (every 5s). A shutdown ends the stream with `last`. Since
  tacplus 2.7 the generated client carries the stream across tokens itself, by make-before-break rotation
  (tacplus-dev/tacplus#322), when the Admiral serves the `AdmiralRotating` sibling (2.7 or later there too); against an
  Admiral on 2.6 it falls back to the plain stream, which the Admiral's server ends at the token's `exp`, and the
  client reconnects, resuming from the cursors.

Each message carries the trace of what caused it: an answer the Admiral request's `trace_id`, a report the trace of
the work that sent it, on every stream it is sent on.

## Validating a report

Every new report is validated (#4, `src/core/validation.rs`), on the report's trace, and sent to the Admiral whatever
that finds: validation sets the report's reproduction, evidence and classification, never whether it is sent.

- **Reproduce, re-run:** the reporter's calls are replayed against the tenant's own services with the tenant's own
  access, 3 times; the report is reproduced only when at least 2 runs fail as reported. A report with no call, or one
  whose calls answered wrongly without an error, is not run, and says so.
- **Evidence:** the reproduction's exchanges, the reporter's calls (method, status and trace id only: their requests
  never leave the tenant), the calls' trace events and log lines, and the versions on the path. Every free text passes
  tacplus's generated credential redaction, and every field is held to the bound the Admiral's validation enforces.
- **Classify:** the first hop of the trace to answer an error places the cause: a service the report names is the
  tenant's code, another hop a platform service, each with a confidence (higher when reproduced); with no trace, a
  reproduced report is the tenant's code at a low confidence and one not reproduced is not classified yet.
- **Not yet reproduced** is sent too, with what was tried and what each attempt saw. The ticket moves to `VALIDATING`,
  then `REPRODUCED` or `NOT_YET_REPRODUCED`.

The tenant's services are reached through the core's port to them (`TenantServices`). tacplus has no path yet for a
service to call its tenant's services by method, nor to read a call's trace, log lines and versions
(tacplus-dev/tacplus#1235, tacplus-dev/tacplus#265), so until it does every report goes out not yet reproduced, saying
why.

## Building

Skipper is a tacplus Rust service (`tacplus.yaml`): the proto package `skipper` (`proto/services/skipper.proto`)
declares it `tenant_owned`, so the generated door refuses every caller outside its instance's tenant. The
compiler line is tacplus 2.8; `tacplus.lock` pins its exact release and build image by digest (`tacplus pin`
moves it, in a commit). Generated code (`target/generated-sources`) is never committed.

```bash
just gates      # the LLM-rule gate, then tacplus build, cargo build --locked and cargo test --locked
```

**The LLM rule** (#5): `src/core/` is the deterministic core, the only part that may hold a client, a token or a write
path; `src/advisor/` is the LLM advisor, whose model is reached only through llmproxy (`depends: [llmproxy]`, by
default the alias `claude-opus-latest`) and whose tools are three reads plus `propose`, which returns a typed
`Proposal` the core validates again. `just llm-rule` (in `just gates`) runs `scripts/llm-rule-gate.sh`, which fails
the build if the advisor's side (`src/advisor/`, `src/core/reads.rs`, `src/core/proposal.rs`) names the generated
model, a chassis crate, a token or client type, a crate path beyond the read trait and the proposals, or a way out
of the process (`std::fs`, `std::net`, ...); its fixture test `scripts/llm-rule-gate-test.sh` runs first.

The build pipeline runs the gates, then its security checks; their cargo-deny reads `deny.toml` (looper-scan's
default policy).

Its service id comes from the global registry (tacplus-dev/registry); `tacplus registry --proto-dir proto`
syncs the lock `proto/registry.yaml`.
