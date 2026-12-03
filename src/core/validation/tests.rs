use std::sync::Mutex;

use skipper_model::types::services::admiral::admiral::{
    Cause, ComponentVersion, Exchange, LogLine, Report, ReproductionStatus,
};
use skipper_model::types::services::skipper::ReportedCall;
use skipper_model::types::sys::trace::trace::{TraceEvent, TraceEventKind, TraceRound};

use super::{outcome, validate, NoTenantAccess, Problem, TenantServices, Unavailable, RUNS};

const CREATE: &str = "orders.Orders/CreateOrder";
const INTERNAL: i32 = 13;

// The tenant's services as a script: each call answers the next code of `codes` (its last one after that), and every
// read answers what it was given. It records the trace each ask carried.
#[derive(Default)]
struct Tenant {
    codes: Mutex<Vec<i32>>,
    events: Vec<TraceEvent>,
    logs: Vec<LogLine>,
    versions: Vec<ComponentVersion>,
    response_json: String,
    asked_on: Mutex<Vec<(&'static str, String)>>,
}

impl Tenant {
    fn answering(codes: &[i32]) -> Self {
        Tenant { codes: Mutex::new(codes.iter().rev().copied().collect()), ..Default::default() }
    }

    fn asked(&self, what: &'static str, trace_id: &str) {
        self.asked_on.lock().unwrap().push((what, trace_id.to_string()));
    }
}

#[async_trait::async_trait]
impl TenantServices for Tenant {
    async fn call(&self, trace_id: &str, method: &str, _request_json: &str) -> Result<Exchange, Unavailable> {
        self.asked("call", trace_id);
        let mut codes = self.codes.lock().unwrap();
        let code = if codes.len() > 1 { codes.pop().unwrap() } else { codes[0] };
        Ok(Exchange {
            method: method.to_string(),
            request_json: r#"{"item":"book"}"#.to_string(),
            response_json: self.response_json.clone(),
            grpc_code: code,
            call_trace_id: "trace-repro".to_string(),
            ..Default::default()
        })
    }

    async fn trace_events(&self, trace_id: &str, _call_trace_id: &str) -> Result<Vec<TraceEvent>, Unavailable> {
        self.asked("trace_events", trace_id);
        Ok(self.events.clone())
    }

    async fn logs(&self, trace_id: &str, _call_trace_id: &str) -> Result<Vec<LogLine>, Unavailable> {
        self.asked("logs", trace_id);
        Ok(self.logs.clone())
    }

    async fn versions(&self, trace_id: &str, _service: &str) -> Result<Vec<ComponentVersion>, Unavailable> {
        self.asked("versions", trace_id);
        Ok(self.versions.clone())
    }
}

fn reported(code: i32) -> ReportedCall {
    ReportedCall {
        method: CREATE.to_string(),
        request_json: r#"{"item":"book","card":"4111 1111 1111 1111"}"#.to_string(),
        grpc_code: code,
        error: "authorization: Bearer abc.def.ghi rejected".to_string(),
        call_trace_id: "trace-reporter".to_string(),
        ..Default::default()
    }
}

fn problem(calls: Vec<ReportedCall>) -> Problem {
    Problem {
        summary: "CreateOrder answers INTERNAL".to_string(),
        details: "I ordered a book".to_string(),
        service: String::new(),
        calls,
        reported_at_ms: 42,
    }
}

fn status(report: &Report) -> ReproductionStatus {
    report.reproduction.as_ref().expect("a reproduction").status()
}

fn attempts(report: &Report) -> String {
    report.reproduction.as_ref().expect("a reproduction").attempts.clone()
}

fn event(service: &str, at: i64, kind: TraceEventKind, error: &str) -> TraceEvent {
    TraceEvent {
        trace_id: "trace-repro".to_string(),
        round: Some(TraceRound { service: service.to_string(), timestamp_ms: at, ..Default::default() }),
        kind: kind as i32,
        error: error.to_string(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_report_failing_as_reported_on_a_re_run_is_reproduced() {
    let tenant = Tenant::answering(&[INTERNAL, 0, INTERNAL]);
    let report = validate(&tenant, "trace-1", "t-1", 1, &problem(vec![reported(INTERNAL)])).await;
    assert_eq!(status(&report), ReproductionStatus::Reproduced);
    let reproduction = report.reproduction.clone().unwrap();
    assert_eq!((reproduction.runs, reproduction.failed), (RUNS, 2));
    // The steps are the first run's exchanges, as the tenant's services gave them back.
    assert_eq!(reproduction.steps.len(), 1);
    assert_eq!(reproduction.steps[0].grpc_code, INTERNAL);
    assert_eq!(reproduction.steps[0].call_trace_id, "trace-repro");
    assert!(attempts(&report).contains("Run 2: orders.Orders/CreateOrder answered Ok (0)."), "{}", attempts(&report));
    assert_eq!((report.report_id.as_str(), report.revision, report.reported_at_ms), ("t-1", 1, 42));
    let (reproduced, detail) = outcome(&report);
    assert!(reproduced);
    assert_eq!(detail, "reproduced: 2 of 3 runs failed as reported");
}

#[tokio::test]
async fn a_failure_seen_once_is_not_yet_reproduced_and_says_what_each_run_saw() {
    let tenant = Tenant::answering(&[INTERNAL, 0, 0]);
    let report = validate(&tenant, "trace-1", "t-1", 1, &problem(vec![reported(INTERNAL)])).await;
    assert_eq!(status(&report), ReproductionStatus::NotYetReproduced);
    let attempts = attempts(&report);
    assert!(attempts.starts_with("The reporter's calls failed as reported in 1 of 3 runs"), "{attempts}");
    assert!(attempts.contains("Run 1: orders.Orders/CreateOrder answered Internal (13), as reported."), "{attempts}");
    assert!(attempts.contains("Run 3: orders.Orders/CreateOrder answered Ok (0)."), "{attempts}");
    let (reproduced, detail) = outcome(&report);
    assert!(!reproduced);
    assert!(detail.starts_with("not yet reproduced, sent to be filed as such and watched: The reporter's calls"));
}

// Every report surfaces: with no way to the tenant's services, it is still a whole report, saying why it was not
// reproduced.
#[tokio::test]
async fn with_no_access_a_report_is_still_whole_and_says_what_was_tried() {
    let report = validate(&NoTenantAccess, "trace-1", "t-1", 1, &problem(vec![reported(INTERNAL)])).await;
    assert_eq!(status(&report), ReproductionStatus::NotYetReproduced);
    let attempts = attempts(&report);
    assert!(attempts.starts_with("Replaying the reporter's 1 call(s): this Skipper has no path yet"), "{attempts}");
    assert!(attempts.contains("Reading the calls' trace events: this Skipper cannot read a trace yet"), "{attempts}");
    assert!(attempts.contains("Reading the calls' log lines:"), "{attempts}");
    assert!(attempts.contains("Reading the versions on the path:"), "{attempts}");
    let classification = report.classification.clone().unwrap();
    assert_eq!((classification.cause(), classification.confidence), (Cause::Unknown, 0));
    let symptom = report.symptom.clone().unwrap();
    assert_eq!((symptom.service.as_str(), symptom.method.as_str(), symptom.grpc_code), ("orders", CREATE, INTERNAL));
    assert!(report.evidence.is_some());
}

#[tokio::test]
async fn a_report_with_no_call_is_not_run_and_says_so() {
    let tenant = Tenant::answering(&[INTERNAL]);
    let report = validate(&tenant, "trace-1", "t-1", 1, &problem(vec![])).await;
    assert_eq!(status(&report), ReproductionStatus::NotYetReproduced);
    assert!(attempts(&report).starts_with("The report names no call to reproduce"));
    assert!(attempts(&report).contains("No call of the report is traced"));
    assert!(tenant.asked_on.lock().unwrap().iter().all(|(what, _)| *what != "call"));
}

#[tokio::test]
async fn a_wrong_answer_is_not_judged() {
    let tenant = Tenant::answering(&[0]);
    let report = validate(&tenant, "trace-1", "t-1", 1, &problem(vec![reported(0)])).await;
    assert_eq!(status(&report), ReproductionStatus::NotYetReproduced);
    assert!(attempts(&report).starts_with("The reporter saw a wrong answer, not an error"));
}

// What leaves the tenant: the reporter's requests never; everything else through the generated credential redaction.
#[tokio::test]
async fn the_evidence_leaves_the_tenant_redacted_and_without_the_reporters_requests() {
    let mut tenant = Tenant::answering(&[INTERNAL]);
    tenant.response_json = r#"{"auth_token":"s3cr3t"}"#.to_string();
    tenant.logs = vec![LogLine {
        service: "orders".to_string(),
        level: "error".to_string(),
        text: "upstream said: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0".to_string(),
        ..Default::default()
    }];
    tenant.events = vec![event("orders", 5, TraceEventKind::InternalResponse, "Authorization: Basic dXNlcjpwYXNz")];
    tenant.versions = vec![
        ComponentVersion { component: "orders".to_string(), version: "1.4.2".to_string(), ..Default::default() },
        ComponentVersion { component: String::new(), version: "0".to_string(), ..Default::default() },
    ];
    let report = validate(&tenant, "trace-1", "t-1", 1, &problem(vec![reported(INTERNAL)])).await;
    let evidence = report.evidence.clone().unwrap();

    // The reporter's call: method, status and trace id only.
    assert_eq!(evidence.exchanges.len(), 1);
    assert_eq!(evidence.exchanges[0].method, CREATE);
    assert_eq!(evidence.exchanges[0].call_trace_id, "trace-reporter");
    assert!(evidence.exchanges[0].request_json.is_empty() && evidence.exchanges[0].response_json.is_empty());

    let everything = format!("{report:?}");
    for secret in ["4111", "abc.def.ghi", "eyJhbGciOiJIUzI1NiJ9", "s3cr3t", "dXNlcjpwYXNz"] {
        assert!(!everything.contains(secret), "{secret} left the tenant: {everything}");
    }
    assert_eq!(evidence.logs.len(), 1);
    assert_eq!(evidence.trace_events.len(), 2, "one read per traced call: the reporter's and the reproduction's");
    // A version with no component would be refused by the Admiral's validation.
    assert_eq!(evidence.versions.len(), 1);
}

#[tokio::test]
async fn the_report_is_held_to_the_admirals_bounds() {
    let mut tenant = Tenant::answering(&[INTERNAL]);
    tenant.response_json = format!(r#"{{"blob":"{}"}}"#, "x".repeat(70_000));
    tenant.logs = (0..1100)
        .map(|_| LogLine { text: "é".repeat(3000), level: "verbose-and-long".to_string(), ..Default::default() })
        .collect();
    let mut long = reported(INTERNAL);
    long.error = "e".repeat(2000);
    let mut p = problem(vec![long]);
    p.summary = "s".repeat(5000);
    let report = validate(&tenant, "trace-1", "t-1", 1, &p).await;

    assert!(report.summary.len() <= 4096);
    assert!(report.symptom.as_ref().unwrap().error.len() <= 1024);
    let reproduction = report.reproduction.as_ref().unwrap();
    assert!(reproduction.attempts.len() <= 8192);
    assert_eq!(reproduction.steps[0].response_json, r#"{"omitted":"over the report's bound"}"#);
    let evidence = report.evidence.as_ref().unwrap();
    assert!(evidence.logs.len() <= 1024);
    assert!(evidence.logs.iter().all(|l| l.text.len() <= 4096 && l.level.len() <= 16));
}

#[tokio::test]
async fn the_first_hop_to_fail_places_the_cause() {
    let classify = |events: Vec<TraceEvent>, codes: &'static [i32]| async move {
        let mut tenant = Tenant::answering(codes);
        tenant.events = events;
        validate(&tenant, "trace-1", "t-1", 1, &problem(vec![reported(INTERNAL)])).await.classification.unwrap()
    };

    // The callee answers first: orders, a service the report names, is where it began.
    let tenant_code = classify(
        vec![
            event("gateway", 9, TraceEventKind::ExternalResponse, "internal"),
            event("orders", 5, TraceEventKind::InternalResponse, "panic in create_order"),
            event("orders", 1, TraceEventKind::InternalRequest, ""),
        ],
        &[INTERNAL],
    )
    .await;
    assert_eq!((tenant_code.cause(), tenant_code.component.as_str(), tenant_code.confidence), (Cause::TenantCode, "orders", 70));

    let platform = classify(
        vec![
            event("orders", 9, TraceEventKind::InternalResponse, "upstream failed"),
            event("stratum", 4, TraceEventKind::InternalResponse, "write refused"),
        ],
        &[INTERNAL],
    )
    .await;
    assert_eq!((platform.cause(), platform.component.as_str(), platform.confidence), (Cause::PlatformService, "stratum", 50));

    // Not reproduced: the same trace, a lower confidence.
    let unsure = classify(vec![event("stratum", 4, TraceEventKind::InternalResponse, "write refused")], &[0]).await;
    assert_eq!((unsure.cause(), unsure.confidence), (Cause::PlatformService, 30));

    let no_trace = classify(vec![], &[INTERNAL]).await;
    assert_eq!((no_trace.cause(), no_trace.component.as_str(), no_trace.confidence), (Cause::TenantCode, "orders", 30));
}

// Trace propagation (tacplus-dev/looper#51): every ask of the tenant's services is caused by the report's validation,
// so each carries its trace.
#[tokio::test]
async fn every_ask_carries_the_trace_of_the_validation() {
    let tenant = Tenant::answering(&[INTERNAL]);
    validate(&tenant, "trace-report-7", "t-1", 1, &problem(vec![reported(INTERNAL)])).await;
    let asked = tenant.asked_on.lock().unwrap().clone();
    for what in ["call", "trace_events", "logs", "versions"] {
        assert!(asked.iter().any(|(w, _)| *w == what), "{what} was asked");
    }
    assert!(asked.iter().all(|(_, trace)| trace == "trace-report-7"), "{asked:?}");
}
