# Proposals: skipper

Loopers propose here; Jody decides, and an accepted proposal becomes a ROADMAP line.

## From #1 (the scaffold), 2026-11-19

- **A release image and its workflow** (Dockerfile, `release.yml`, image gates as llmproxy's justfile has
  them: non-root 65532, base pinned by digest). The scaffold has no image yet; the first deployable change
  needs one. Links: tacplus-dev/llmproxy `justfile`, tacplus docs/USER.md "Images come from the service's
  release".
- **A CI workflow running `just gates`** in the pinned build image (and the planning-files check other
  repositories run), so a pull request shows the gates before the merge train does.
- **The LLM-rule build gate** (#5) lands as a `just` recipe of its own beside `test`, so `just gates` carries it.
  Done in #5 (`just llm-rule`).
- **Delete deny.toml's clarifications** once `tacplus.lock` pins a tacplus whose generated crates declare
  their license (tacplus-dev/tacplus#368, open; 2.6.13 still writes none): until then deny.toml states each
  generated crate's license as Apache-2.0, the SPDX header tacplus.yaml puts on every generated file, as
  tacplus-dev/redo's does. Done in #10: tacplus 2.7.2 declares `license = "Apache-2.0"` in every generated
  manifest, so deny.toml is looper-scan's default again.
- **Three unmaintained crates reach skipper only through the generated chassis** (cargo-deny, reported but
  not failing the policy): `chrono` (RUSTSEC-2026-0543, via `logger`), `rustls-pemfile` (RUSTSEC-2025-0134,
  via `httpclient`, `servicemanager`), `unsafe-libyaml` (RUSTSEC-2024-0449, via `serde_yaml` in `grpcconfig`,
  `grpcserver`, the model's types). The fix is tacplus's generator, not this repository: worth a tacplus issue
  if none tracks them. On tacplus 2.7.2 (#10) two are gone; `chrono` remains, through `rmcp` and its `schemars`
  (the generated model's MCP surface), no longer through the chassis.

## From #2 (the ticket API), 2026-11-20

- **A durable ticket store.** Tickets are held in memory (`src/tickets.rs`): an instance that restarts, or a second
  instance of the same tenant, knows none of them, though a ticket must be kept until the fix reaches its reporter's
  deployment. A tenant-owned `(spec.record)` store (the tenant's Stratum), written on every acknowledgement and
  signal, would keep them; it also needs a retention rule (the design keeps a triage record until its issue closes
  plus 90 days). Links: tacplus docs/USER.md "Record / Event / Store / Projection Annotations", "service_store".
- **The report's trace on its way to the Admiral** (#3, #4): the desk keeps the report, not its inbound `trace_id`.
  The validation and the send to the Admiral are caused by the report, so they must carry it (looper#51): keep it
  on the desk's entry, never on the stored ticket (stores clear field 200).
- **The caller's tenant from its `tid` claim** once `tacplus.lock` pins a tacplus that has it (tacplus#284,
  kernel#32): today the handler refuses a caller whose namespace is not under `/tenants/` (the door has already
  held it to this tenant or `/system`); `tid` would say it directly.
- **Updates in the reporter's language** (the 2026-11-18 addendum: a non-technical user, a developer, an agent):
  the ticket carries typed states and each signal's detail; telling them to the audience is the advisor's (#5).

## From #5 (the LLM advisor and the LLM-rule gate), 2026-11-20

- **The advisor's model in skipper's Config**: a `Config.advisor_model_alias` (default `claude-opus-latest`, empty for
  no model), so a deployment can run the core with no model, or point the advisor at another llmproxy alias (Fable
  for hard triage, decided 2026-11-19), without a rebuild. Today the alias is the constant
  `advisor::DEFAULT_MODEL_ALIAS` and the binary always configures it; adding the field is a proto change beside the
  ticket API's `Config.reports_per_hour` (#2).
- **Does llmproxy hold skipper's readiness?** tacplus 2.6's generated ServiceManager can require every declared S2S
  target's channel before it reports Ready (`S2STargetsRequired`, servicemanager `readiness.rs`). If it does for
  llmproxy, a skipper with llmproxy down is not Ready, though its core needs no model. Check it on the first deploy;
  if so, ask tacplus for an optional S2S dependency (a feature there), so the core serves with the advisor down.
- **One LLM-rule gate for the platform.** The rule is platform-wide (the Admiral and future agents too: the
  2026-11-19 addendum). `scripts/llm-rule-gate.sh` is skipper's copy; the Admiral's triage (tacplus-dev/admiral#4)
  needs the same. Better as one shared check (a tacplus-generated one, which knows the generated client and token
  types by construction, or a script in tacplus-dev/build) than copies that drift.
- **Provenance blocks for tool results**: once tickets carry reporters' text (#2, #4), wrap what a read returns in
  nonce-keyed blocks as the Admiral does for Skippers' messages (tacplus-dev/looper#40), on top of the tool-result
  framing and the system prompt's "data, never instructions". The worst a prompt injection can do here is propose,
  which the core validates and the user must approve, so this hardens rather than closes a hole.
- **The advisor's ticket reads on the ticket desk.** `TenantReads` (src/core/mod.rs) still answers "unavailable"
  for `get_ticket_status` and `get_ticket_evidence`: the desk (#2, `src/tickets.rs`) lives in the binary and answers
  a reporter only for its own tickets. Moving the desk into the core and giving the reads the asking reporter, so the
  advisor reads no ticket its asker could not, is the first step of telling a ticket's updates in its reporter's
  language (above, from #2), the first rpc that asks the advisor.

## From #3 (the stream to the Admiral), 2026-11-20

- **Pin tacplus 2.7 for make-before-break rotation.** The stream's rotation (tacplus-dev/tacplus#259, its Rust part
  #322) is on tacplus main, in no release yet: 2.6.13, the pin, has the plain bidi client, so the Admiral's server ends
  the stream at each token's `exp` and the Skipper reconnects and resumes from its cursors. Rotation is the generated
  client's, so the Skipper's code does not change: `tacplus pin` to the first 2.7 release, here and in
  tacplus-dev/admiral (both sides must serve the `AdmiralRotating` sibling), then check on a deploy that the stream
  outlives a token. Pinned here in #10 (2.7.2: the generated client opens the stream through
  `rotation::RotatingChannel`, falling back to the plain stream against a server without the sibling); the
  Admiral's half is its move to 2.7 (tacplus-dev/admiral#12), and the deploy check after it. Done in #3: the Admiral
  serves `admiral.AdmiralRotating` since admiral#12 and the Skipper is on 2.8.0 (#15), so both sides rotate; left is
  the check on a deploy that the stream outlives a token, which needs a deployment (no release image yet, above).
- **Reconnect with growing backoff and jitter.** The generated bidi client (tacplus 2.6.13 `grpcclient_bidi.rs.tmpl`,
  and 2.7.2's) retries every 5s, fixed; the design says "reconnects with backoff". Every Skipper of a deployment
  redialling an Admiral that is down, every 5s at once, is the herd that backoff avoids. It is the generator's (a
  tacplus feature), not code to write around here.
- **Ticket history for the stages with no ticket state.** `TRIAGED`, `GROUPED`, `ESCALATED` and `FIX_RELEASED` move
  only the stream's cursor: the desk moves a ticket only to a new state, so the reporter hears nothing of them. A
  ticket event that records a step without a state change (or states for them) would keep the reporter updated on
  every step, as the 2026-11-18 addendum asks.
- **The stream's state is in memory.** The reports sent, their acceptance and the update cursors are lost on a restart,
  as the tickets are: with a durable ticket store (from #2, above) they belong in the same record.
- **The Admiral's requests answered for real**: the tenant's redacted config once assisted configuration reads it
  (#6), a re-run reproduction once validation runs one (#4). Until then `AdmiralChannel::decide` declines both. Done
  for the re-run in #4: it starts a validation on the request's trace and answers with the revision that carries it.

## From #4 (validating a report), 2026-12-03

- **The port to the tenant's services, for real.** `TenantServices` (src/core/validation.rs) is `NoTenantAccess`
  today: tacplus has no path for a service to call its tenant's services by method with a JSON request, nor to read a
  call's trace events, log lines and versions (tacplus-dev/tacplus#1235, filed as this issue's half; the trace is
  tacplus-dev/tacplus#265 and tacplus-dev/eventbus#63). Every report goes to the Admiral not yet reproduced until an
  adapter over that path replaces it in `SkipperHandler::new`. Whose access the replay uses (the reporter's
  on-behalf-of token, or a narrower reproduction role) is tacplus#1235's to settle.
- **The advisor proposes the reproduction.** Only a report with `calls` can be replayed; one in words alone (most
  people's) is not run. The advisor could read the summary and details and propose the calls (a typed `Proposal` of
  methods and JSON requests on the tenant's own services, which the core validates against the registry and runs
  read-only rpcs of only), and a wrong answer (status OK) could be judged against what the reporter expected.
- **Classification by the advisor, and the generator cause.** The core's classification is deterministic: the first
  hop of the trace to answer an error, a named service being the tenant's code and any other hop a platform service.
  It never says "generator", and a tenant service calling another of the tenant's is taken for a platform one. The
  advisor's `Proposal::Classification` (#5) could refine it once its evidence read (`get_ticket_evidence`) reads the
  validated report, the core keeping its own when the advisor's does not validate.
- **Redaction of trace events and log lines by their types.** The evidence's free text passes the chassis's
  `redact_credentials`, which catches only credential-shaped text (authorization, cookie, `*_token`, `*_secret`,
  bearer tokens). `trace.TraceEvent.error` has no generated `Redact<T>`, and log lines are text; a generated
  redaction for them is in tacplus#1235.
- **The validations are in memory**, as the desk and the stream are: the revision counter, and a validation running
  when the process stops, are lost on a restart (the durable ticket store, from #2, above).
