use std::sync::{Arc, Mutex};
use std::time::Duration;

use servicemanager::auth::Caller;
use skipper::core::admiral::{AdmiralChannel, Outbox};
use skipper::core::validation::{NoTenantAccess, TenantServices, Unavailable};
use skipper_model::s2sm::internal::grpc::servers::services::skipper::tickets::TicketsHandler;
use skipper_model::types::services::admiral::admiral::{
    admiral_message, admiral_request, request_answer, skipper_message, AdmiralMessage, AdmiralRequest,
    ComponentVersion, Exchange, LogLine, ReproduceRequest, ReproductionStatus, SkipperMessage,
};
use skipper_model::types::services::skipper::{CreateTicketRequest, ReportedCall, TicketState};
use skipper_model::types::sys::trace::trace::TraceEvent;

use crate::service::TicketsService;
use crate::tickets::TicketDesk;
use crate::validation::Validations;

const ALICE: &str = "spiffe://example.com/tenants/acme/users/alice";
const CREATE: &str = "orders.Orders/CreateOrder";

// The tenant's services, failing every call with INTERNAL; it records the trace each ask carried.
#[derive(Default)]
struct Failing(Mutex<Vec<String>>);

#[async_trait::async_trait]
impl TenantServices for Failing {
    async fn call(&self, trace_id: &str, method: &str, _request_json: &str) -> Result<Exchange, Unavailable> {
        self.0.lock().unwrap().push(trace_id.to_string());
        Ok(Exchange { method: method.to_string(), grpc_code: 13, ..Default::default() })
    }

    async fn trace_events(&self, trace_id: &str, _call_trace_id: &str) -> Result<Vec<TraceEvent>, Unavailable> {
        self.0.lock().unwrap().push(trace_id.to_string());
        Ok(vec![])
    }

    async fn logs(&self, trace_id: &str, _call_trace_id: &str) -> Result<Vec<LogLine>, Unavailable> {
        self.0.lock().unwrap().push(trace_id.to_string());
        Ok(vec![])
    }

    async fn versions(&self, trace_id: &str, _service: &str) -> Result<Vec<ComponentVersion>, Unavailable> {
        self.0.lock().unwrap().push(trace_id.to_string());
        Ok(vec![])
    }
}

struct Setup {
    desk: Arc<TicketDesk>,
    channel: Arc<AdmiralChannel>,
    _outbox: Outbox,
    service: TicketsService,
}

fn setup(tenant: Arc<dyn TenantServices>) -> Setup {
    let desk = Arc::new(TicketDesk::default());
    let (channel, outbox) = AdmiralChannel::new(desk.clone());
    let validations = Arc::new(Validations::new(desk.clone(), channel.clone(), tenant));
    channel.set_reproducer(validations.clone());
    Setup { service: TicketsService::with_validations(desk.clone(), validations), desk, channel, _outbox: outbox }
}

fn alice() -> Caller {
    let mut token = token::token::Token::new();
    token.set_subject(ALICE).unwrap();
    token.set_namespace("/tenants/acme").unwrap();
    Caller::new(token, "request-1".to_string())
}

fn create(trace_id: &str, calls: Vec<ReportedCall>) -> CreateTicketRequest {
    CreateTicketRequest {
        tenant: "aaaaaaaa".to_string(),
        summary: "CreateOrder answers INTERNAL".to_string(),
        client_request_id: "req-1".to_string(),
        calls,
        trace_id: trace_id.to_string(),
        ..Default::default()
    }
}

fn failing_call() -> ReportedCall {
    ReportedCall { method: CREATE.to_string(), grpc_code: 13, ..Default::default() }
}

type Sent = Vec<(String, u32, ReproductionStatus, String)>;

/// The report revisions the channel still has to get accepted, as (id, revision, status, trace), once `done` says so.
async fn sent(channel: &AdmiralChannel, done: impl Fn(&Sent) -> bool) -> Sent {
    let reports = |messages: Vec<SkipperMessage>| -> Sent {
        messages
            .into_iter()
            .filter_map(|m| match m.body {
                Some(skipper_message::Body::Report(r)) => {
                    Some((r.report_id, r.revision, r.reproduction.unwrap_or_default().status(), m.trace_id))
                }
                _ => None,
            })
            .collect()
    };
    for _ in 0..200 {
        let got = reports(channel.opening());
        if done(&got) {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not sent: {:?}", reports(channel.opening()));
}

// Every report surfaces: with no way to the tenant's services yet, a new report is validated, its ticket says it is
// not yet reproduced, and the report goes to the Admiral as such, once, however often the reporter retries.
#[tokio::test]
async fn a_new_report_is_validated_and_sent_even_unreproduced() {
    let s = setup(Arc::new(NoTenantAccess));
    let ticket = s.service.create_ticket(Some(&alice()), create("trace-in", vec![failing_call()])).await.unwrap().ticket.unwrap();
    let id = ticket.ticket_id.clone();
    assert_eq!(sent(&s.channel, |g| !g.is_empty()).await, vec![(id.clone(), 1, ReproductionStatus::NotYetReproduced, "trace-in".to_string())]);

    let ticket = s.desk.get(ALICE, &id).unwrap();
    let states: Vec<TicketState> = ticket.history.iter().map(|e| e.state()).collect();
    assert_eq!(states, vec![TicketState::Received, TicketState::Validating, TicketState::NotYetReproduced]);
    assert!(ticket.history[2].detail.starts_with("not yet reproduced, sent to be filed as such and watched: Replaying"));

    // A retry is the same ticket and starts nothing: no second revision.
    s.service.create_ticket(Some(&alice()), create("trace-again", vec![failing_call()])).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sent(&s.channel, |g| !g.is_empty()).await[0].1, 1);
}

// Trace propagation (tacplus-dev/looper#51): CreateTicket's validation is caused by the report, so every call it makes
// to the tenant's services and the report it sends carry the inbound trace_id.
#[tokio::test]
async fn create_ticket_carries_its_trace_to_every_call_of_its_validation() {
    let tenant = Arc::new(Failing::default());
    let s = setup(tenant.clone());
    let ticket = s.service.create_ticket(Some(&alice()), create("trace-in", vec![failing_call()])).await.unwrap().ticket.unwrap();
    let got = sent(&s.channel, |g| !g.is_empty()).await;
    assert_eq!(got, vec![(ticket.ticket_id.clone(), 1, ReproductionStatus::Reproduced, "trace-in".to_string())]);
    let asked = tenant.0.lock().unwrap().clone();
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|t| t == "trace-in"), "{asked:?}");
    assert_eq!(s.desk.get(ALICE, &ticket.ticket_id).unwrap().state(), TicketState::Reproduced);
}

// The Admiral asks for a re-run: it runs on the request's trace and goes as the report's next revision.
#[tokio::test]
async fn the_admirals_reproduce_request_sends_the_next_revision_on_its_trace() {
    let tenant = Arc::new(Failing::default());
    let s = setup(tenant.clone());
    let id = s.service.create_ticket(Some(&alice()), create("trace-in", vec![failing_call()])).await.unwrap().ticket.unwrap().ticket_id;
    sent(&s.channel, |g| !g.is_empty()).await;
    tenant.0.lock().unwrap().clear();

    let request = AdmiralMessage {
        body: Some(admiral_message::Body::Request(AdmiralRequest {
            request_id: "r-1".to_string(),
            kind: Some(admiral_request::Kind::Reproduce(ReproduceRequest { report_id: id.clone(), ..Default::default() })),
            ..Default::default()
        })),
        trace_id: "trace-admiral".to_string(),
        ..Default::default()
    };
    let answer = s.channel.receive(request, 1);
    match &answer[0].body {
        Some(skipper_message::Body::Answer(a)) => {
            assert_eq!(a.outcome, Some(request_answer::Outcome::ReproducedRevision(2)))
        }
        other => panic!("not an answer: {other:?}"),
    }
    // The channel holds the newest revision until the Admiral accepts it.
    let got = sent(&s.channel, |g| g.first().is_some_and(|r| r.1 == 2)).await;
    assert_eq!(got, vec![(id, 2, ReproductionStatus::Reproduced, "trace-admiral".to_string())]);
    assert!(tenant.0.lock().unwrap().iter().all(|t| t == "trace-admiral"));
}
