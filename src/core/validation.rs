//! The validation of a report (#4): the Skipper reproduces it against the tenant's own services with the tenant's own
//! access, re-runs it, gathers the evidence (requests, responses, trace ids, trace events, log lines, versions) and
//! classifies its cause with a confidence, into the typed `admiral.Report` the stream sends (tacplus-dev/roadmap
//! decisions/skipper-and-admiral-2026-11-01.md, the 2026-11-19 addenda).
//!
//! - Every report surfaces: validation sets the report's reproduction status, evidence and classification, never
//!   whether it is sent. One not yet reproduced is sent too, with what was tried and what each attempt saw.
//! - A reproduction counts only re-run: the reporter's calls are run `RUNS` times, and the report is reproduced when
//!   at least two runs fail as reported.
//! - What leaves the tenant is what the tenant's services gave back through their generated redaction, and every free
//!   text of it passes tacplus's generated credential redaction again here. The reporter's own requests never leave:
//!   of a reported call only its method, status and trace id do. Nothing in a report names its reporter.
//!
//! The tenant's services are reached through `TenantServices`, the core's port to them. tacplus has no path yet for a
//! service to call its tenant's services by method, nor to read a trace, its log lines and the versions on it
//! (tacplus-dev/tacplus#1235; tacplus-dev/tacplus#265 for the trace), so the binary's port is `NoTenantAccess`, which says so in every
//! report's attempts: each one goes to the Admiral as not yet reproduced until that path lands.

use std::collections::BTreeSet;

use logger::redact::redact_credentials;
use skipper_model::types::services::admiral::admiral::{
    Cause, Classification, ComponentVersion, Evidence, Exchange, LogLine, Report, Reproduction, ReproductionStatus,
    Symptom,
};
use skipper_model::types::services::skipper::ReportedCall;
use skipper_model::types::sys::trace::trace::{TraceEvent, TraceEventKind};

/// How many times a reproduction is run.
pub const RUNS: u32 = 3;
/// How many of those must fail as reported for the report to count as reproduced: it failed, and failed again.
pub const REPRODUCED_AT: u32 = 2;

// The bounds of `admiral.Report` (tacplus-dev/admiral proto/services/admiral.proto): the Admiral's generated
// validation refuses a message past any of them, so the report is held to them here.
const MAX_SUMMARY: usize = 4096;
const MAX_ATTEMPTS: usize = 8192;
const MAX_EXCHANGES: usize = 64;
const MAX_JSON: usize = 65536;
const MAX_METHOD: usize = 256;
const MAX_CALL_TRACE_ID: usize = 64;
const MAX_TRACE_EVENTS: usize = 1024;
const MAX_TRACE_ERROR: usize = 512;
const MAX_LOGS: usize = 1024;
const MAX_LOG_TEXT: usize = 4096;
const MAX_LOG_LEVEL: usize = 16;
const MAX_VERSIONS: usize = 256;
const MAX_VERSION: usize = 64;
const MAX_SERVICE: usize = 128;
const MAX_SYMPTOM_ERROR: usize = 1024;
const MAX_RATIONALE: usize = 4096;

/// Why the tenant's services could not be asked something: said in the report's attempts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The core's port to the tenant's own services, with the tenant's own access. Each call carries the `trace_id` of
/// the work that caused it (the report, or the Admiral's request to re-run it).
#[async_trait::async_trait]
pub trait TenantServices: Send + Sync {
    /// Calls `method` ("<package>.<Service>/<Method>") with `request_json` (proto3 JSON). The exchange comes back
    /// with its request and response through the generated redaction of their types, and the call's own trace id.
    async fn call(&self, trace_id: &str, method: &str, request_json: &str) -> Result<Exchange, Unavailable>;

    /// The trace events of the call traced as `call_trace_id`.
    async fn trace_events(&self, trace_id: &str, call_trace_id: &str) -> Result<Vec<TraceEvent>, Unavailable>;

    /// The log lines the tenant's services wrote for the call traced as `call_trace_id`.
    async fn logs(&self, trace_id: &str, call_trace_id: &str) -> Result<Vec<LogLine>, Unavailable>;

    /// The releases on the path of `service`, as the tenant sees them.
    async fn versions(&self, trace_id: &str, service: &str) -> Result<Vec<ComponentVersion>, Unavailable>;
}

/// The port while tacplus has no path to the tenant's services: every ask is unavailable, saying why.
#[derive(Debug, Default)]
pub struct NoTenantAccess;

const NO_CALL_PATH: &str = "this Skipper has no path yet to call its tenant's services by method (tacplus-dev/tacplus#1235)";

#[async_trait::async_trait]
impl TenantServices for NoTenantAccess {
    async fn call(&self, _trace_id: &str, _method: &str, _request_json: &str) -> Result<Exchange, Unavailable> {
        Err(Unavailable(NO_CALL_PATH.to_string()))
    }

    async fn trace_events(&self, _trace_id: &str, _call_trace_id: &str) -> Result<Vec<TraceEvent>, Unavailable> {
        Err(Unavailable("this Skipper cannot read a trace yet (tacplus-dev/tacplus#265)".to_string()))
    }

    async fn logs(&self, _trace_id: &str, _call_trace_id: &str) -> Result<Vec<LogLine>, Unavailable> {
        Err(Unavailable("this Skipper cannot read its tenant's log lines yet (tacplus-dev/tacplus#1235)".to_string()))
    }

    async fn versions(&self, _trace_id: &str, _service: &str) -> Result<Vec<ComponentVersion>, Unavailable> {
        Err(Unavailable("this Skipper cannot read the versions on a call's path yet (tacplus-dev/tacplus#1235)".to_string()))
    }
}

/// A report as validation reads it: the reporter's words and calls, without the reporter.
#[derive(Debug, Clone, Default)]
pub struct Problem {
    pub summary: String,
    pub details: String,
    pub service: String,
    pub calls: Vec<ReportedCall>,
    pub reported_at_ms: i64,
}

/// Validates `problem` into revision `revision` of the report `report_id`, on `trace_id`, the trace of the work that
/// caused it. It always gives a report: one it could not reproduce says what it tried and saw.
pub async fn validate(
    tenant: &dyn TenantServices,
    trace_id: &str,
    report_id: &str,
    revision: u32,
    problem: &Problem,
) -> Report {
    let mut attempts = Vec::new();
    let mut evidence = Evidence::default();
    let reproduction = reproduce(tenant, trace_id, problem, &mut attempts).await;

    // The reporter's own calls: what of them may leave the tenant (method, status, trace id), never their requests.
    evidence.exchanges = problem
        .calls
        .iter()
        .take(MAX_EXCHANGES)
        .map(|c| Exchange {
            method: c.method.clone(),
            grpc_code: c.grpc_code,
            call_trace_id: c.call_trace_id.clone(),
            ..Default::default()
        })
        .collect();

    // The traces of the reporter's calls and of the reproduction's, each read once.
    let traced: BTreeSet<&str> = problem
        .calls
        .iter()
        .map(|c| c.call_trace_id.as_str())
        .chain(reproduction.steps.iter().map(|s| s.call_trace_id.as_str()))
        .filter(|t| !t.is_empty())
        .collect();
    if traced.is_empty() {
        attempts.push("No call of the report is traced: no trace events or log lines were read.".to_string());
    }
    let mut trace_unavailable = None;
    let mut logs_unavailable = None;
    for call_trace_id in &traced {
        match tenant.trace_events(trace_id, call_trace_id).await {
            Ok(events) => evidence.trace_events.extend(events),
            Err(e) => trace_unavailable = Some(e),
        }
        match tenant.logs(trace_id, call_trace_id).await {
            Ok(lines) => evidence.logs.extend(lines),
            Err(e) => logs_unavailable = Some(e),
        }
    }
    if let Some(e) = trace_unavailable {
        attempts.push(format!("Reading the calls' trace events: {e}."));
    }
    if let Some(e) = logs_unavailable {
        attempts.push(format!("Reading the calls' log lines: {e}."));
    }

    let services = services_of(problem);
    let mut versions_unavailable = None;
    for service in &services {
        match tenant.versions(trace_id, service).await {
            Ok(versions) => evidence.versions.extend(versions),
            Err(e) => versions_unavailable = Some(e),
        }
    }
    if let Some(e) = versions_unavailable {
        attempts.push(format!("Reading the versions on the path: {e}."));
    }

    let classification = classify(&reproduction, &evidence.trace_events, &services);
    let mut report = Report {
        report_id: report_id.to_string(),
        revision,
        reported_at_ms: problem.reported_at_ms,
        summary: problem.summary.clone(),
        symptom: Some(symptom(problem)),
        reproduction: Some(Reproduction { attempts: attempts.join("\n"), ..reproduction }),
        evidence: Some(evidence),
        classification: Some(classification),
        ..Default::default()
    };
    redact_and_bound(&mut report);
    report
}

/// Whether a report was reproduced, in the words a ticket's history keeps.
pub fn outcome(report: &Report) -> (bool, String) {
    let reproduction = report.reproduction.clone().unwrap_or_default();
    if reproduction.status() == ReproductionStatus::Reproduced {
        (true, format!("reproduced: {} of {} runs failed as reported", reproduction.failed, reproduction.runs))
    } else {
        let first = reproduction.attempts.lines().next().unwrap_or("").to_string();
        (false, format!("not yet reproduced, sent to be filed as such and watched: {first}"))
    }
}

/// Runs the reporter's calls `RUNS` times, recording what each run saw in `attempts`. The steps are the first run's
/// exchanges.
async fn reproduce(tenant: &dyn TenantServices, trace_id: &str, problem: &Problem, attempts: &mut Vec<String>) -> Reproduction {
    let mut reproduction = Reproduction { status: ReproductionStatus::NotYetReproduced as i32, ..Default::default() };
    if problem.calls.is_empty() {
        attempts.push(
            "The report names no call to reproduce: its summary and details were read, and nothing was run."
                .to_string(),
        );
        return reproduction;
    }
    if problem.calls.iter().all(|c| c.grpc_code == 0) {
        attempts.push(
            "The reporter saw a wrong answer, not an error: whether an answer is right is not something this Skipper \
             judges yet, so nothing was run."
                .to_string(),
        );
        return reproduction;
    }
    for run in 1..=RUNS {
        let mut seen = Vec::new();
        let mut failed = false;
        for call in &problem.calls {
            let exchange = match tenant.call(trace_id, &call.method, &call.request_json).await {
                Ok(exchange) => exchange,
                Err(e) => {
                    attempts.push(format!("Replaying the reporter's {} call(s): {e}.", problem.calls.len()));
                    return reproduction;
                }
            };
            let as_reported = call.grpc_code != 0 && exchange.grpc_code == call.grpc_code;
            failed |= as_reported;
            seen.push(format!(
                "{} answered {}{}",
                call.method,
                code_name(exchange.grpc_code),
                if as_reported { ", as reported" } else { "" }
            ));
            if run == 1 {
                reproduction.steps.push(exchange);
            }
        }
        reproduction.runs = run;
        if failed {
            reproduction.failed += 1;
        }
        attempts.push(format!("Run {run}: {}.", seen.join("; ")));
    }
    if reproduction.failed >= REPRODUCED_AT {
        reproduction.status = ReproductionStatus::Reproduced as i32;
    } else {
        attempts.insert(
            0,
            format!(
                "The reporter's calls failed as reported in {} of {} runs, fewer than the {REPRODUCED_AT} a \
                 reproduction needs.",
                reproduction.failed, reproduction.runs
            ),
        );
    }
    reproduction
}

/// The services a report names: its own, and the package of each call's method.
fn services_of(problem: &Problem) -> Vec<String> {
    let mut services = BTreeSet::new();
    if !problem.service.is_empty() {
        services.insert(problem.service.clone());
    }
    for call in &problem.calls {
        if let Some(package) = package_of(&call.method) {
            services.insert(package.to_string());
        }
    }
    services.into_iter().collect()
}

/// The proto package of "<package>.<Service>/<Method>".
fn package_of(method: &str) -> Option<&str> {
    let service = method.split('/').next()?;
    let (package, _) = service.rsplit_once('.')?;
    Some(package).filter(|p| !p.is_empty())
}

/// The failure in typed form: the first call the reporter saw fail, else the first.
fn symptom(problem: &Problem) -> Symptom {
    let call = problem.calls.iter().find(|c| c.grpc_code != 0).or(problem.calls.first());
    Symptom {
        service: if problem.service.is_empty() {
            call.and_then(|c| package_of(&c.method)).unwrap_or("").to_string()
        } else {
            problem.service.clone()
        },
        method: call.map(|c| c.method.clone()).unwrap_or_default(),
        grpc_code: call.map_or(0, |c| c.grpc_code),
        error: call.map(|c| c.error.clone()).unwrap_or_default(),
        ..Default::default()
    }
}

/// Where the cause lives, with how sure the core is. The first hop of the trace to answer an error is where the
/// failure began (a callee answers before its caller): a service the report names is the tenant's code, the common
/// case (2026-11-18); any other hop is a platform service's. With no trace, a reproduced report is the tenant's code at
/// a low confidence, and one not reproduced is not classified yet. The Admiral triages it again with what only
/// `/system` sees.
fn classify(reproduction: &Reproduction, events: &[TraceEvent], services: &[String]) -> Classification {
    let reproduced = reproduction.status() == ReproductionStatus::Reproduced;
    let origin = events
        .iter()
        .filter(|e| {
            !e.error.is_empty()
                && matches!(e.kind(), TraceEventKind::InternalResponse | TraceEventKind::ExternalResponse)
        })
        .filter_map(|e| e.round.as_ref().map(|r| (r.timestamp_ms, r.service.as_str())))
        .filter(|(_, service)| !service.is_empty())
        .min();
    match origin {
        Some((_, service)) if services.iter().any(|s| s == service) => Classification {
            cause: Cause::TenantCode as i32,
            component: service.to_string(),
            confidence: if reproduced { 70 } else { 40 },
            rationale: format!("the first hop of the trace to answer an error is {service}, a service the report names"),
            ..Default::default()
        },
        Some((_, service)) => Classification {
            cause: Cause::PlatformService as i32,
            component: service.to_string(),
            confidence: if reproduced { 50 } else { 30 },
            rationale: format!(
                "the first hop of the trace to answer an error is {service}, not a service the report names"
            ),
            ..Default::default()
        },
        None if reproduced => Classification {
            cause: Cause::TenantCode as i32,
            component: services.first().cloned().unwrap_or_default(),
            confidence: 30,
            rationale: "reproduced with no trace to place the failure; a service's own code is the common case"
                .to_string(),
            ..Default::default()
        },
        None => Classification {
            cause: Cause::Unknown as i32,
            confidence: 0,
            rationale: "not reproduced yet, and no trace places the failure".to_string(),
            ..Default::default()
        },
    }
}

/// The name of a gRPC status code.
fn code_name(code: i32) -> String {
    format!("{:?} ({code})", tonic::Code::from(code))
}

/// Passes every free text of the report through tacplus's generated credential redaction and holds every field to
/// the bound the Admiral's generated validation enforces, so the report is never refused for its size.
fn redact_and_bound(report: &mut Report) {
    report.summary = clean(&report.summary, MAX_SUMMARY);
    if let Some(symptom) = report.symptom.as_mut() {
        symptom.service = clean(&symptom.service, MAX_SERVICE);
        symptom.method = clean(&symptom.method, MAX_METHOD);
        symptom.error = clean(&symptom.error, MAX_SYMPTOM_ERROR);
    }
    if let Some(reproduction) = report.reproduction.as_mut() {
        reproduction.attempts = clean(&reproduction.attempts, MAX_ATTEMPTS);
        reproduction.steps.truncate(MAX_EXCHANGES);
        reproduction.steps.iter_mut().for_each(exchange);
    }
    if let Some(evidence) = report.evidence.as_mut() {
        evidence.exchanges.truncate(MAX_EXCHANGES);
        evidence.exchanges.iter_mut().for_each(exchange);
        evidence.trace_events.truncate(MAX_TRACE_EVENTS);
        for event in evidence.trace_events.iter_mut() {
            event.error = clean(&event.error, MAX_TRACE_ERROR);
        }
        evidence.logs.truncate(MAX_LOGS);
        for line in evidence.logs.iter_mut() {
            line.service = clean(&line.service, MAX_SERVICE);
            line.level = clean(&line.level, MAX_LOG_LEVEL);
            line.text = clean(&line.text, MAX_LOG_TEXT);
        }
        evidence.versions.retain(|v| !v.component.is_empty());
        evidence.versions.truncate(MAX_VERSIONS);
        for version in evidence.versions.iter_mut() {
            version.component = clean(&version.component, MAX_SERVICE);
            version.version = clean(&version.version, MAX_VERSION);
        }
    }
    if let Some(classification) = report.classification.as_mut() {
        classification.component = clean(&classification.component, MAX_SERVICE);
        classification.rationale = clean(&classification.rationale, MAX_RATIONALE);
    }
}

fn exchange(e: &mut Exchange) {
    e.method = clean(&e.method, MAX_METHOD);
    e.call_trace_id = clean(&e.call_trace_id, MAX_CALL_TRACE_ID);
    // JSON cut short is not JSON: one past its bound is left out, and says so.
    for json in [&mut e.request_json, &mut e.response_json] {
        let redacted = redact_credentials(json);
        *json = if redacted.len() > MAX_JSON { r#"{"omitted":"over the report's bound"}"#.to_string() } else { redacted };
    }
}

/// `s` through the generated credential redaction, cut to `max` bytes on a character boundary.
fn clean(s: &str, max: usize) -> String {
    let mut s = redact_credentials(s);
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

#[cfg(test)]
mod tests;
