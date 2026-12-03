//! Runs the validation of each report (#4, `skipper::core::validation`): when the report is taken, and again when the
//! Admiral asks for its reproduction to be re-run. Each run moves the ticket (VALIDATING, then REPRODUCED or
//! NOT_YET_REPRODUCED: forward only, so a re-run of a ticket further on moves nothing) and sends the report's next
//! revision to the Admiral, whatever it found: validation never decides whether a report is sent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use skipper::core::admiral::{AdmiralChannel, Reproducer};
use skipper::core::validation::{self, Problem, TenantServices};
use skipper_model::types::services::skipper::TicketState;

use crate::tickets::TicketDesk;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// What one run needs: the desk it moves, the channel it sends on and the tenant's services it asks.
#[derive(Clone)]
struct Runner {
    desk: Arc<TicketDesk>,
    admiral: Arc<AdmiralChannel>,
    tenant: Arc<dyn TenantServices>,
}

impl Runner {
    async fn run(&self, trace_id: &str, ticket_id: &str, revision: u32, problem: Problem) {
        // A re-run of a ticket past VALIDATING moves nothing: a ticket moves forward only.
        let _ = self.desk.advance(ticket_id, TicketState::Validating, "checking the report against your tenant's services", now_ms());
        let report = validation::validate(self.tenant.as_ref(), trace_id, ticket_id, revision, &problem).await;
        let (reproduced, detail) = validation::outcome(&report);
        let to = if reproduced { TicketState::Reproduced } else { TicketState::NotYetReproduced };
        let _ = self.desk.advance(ticket_id, to, &detail, now_ms());
        tracing::info!(ticket_id, revision, reproduced, "report validated");
        if let Err(e) = self.admiral.send_report(trace_id, report) {
            tracing::warn!(ticket_id, revision, error = %e, "the report was not sent");
        }
    }
}

/// The report's validations, each revision numbered: 1 for the first run, one more for each re-run.
pub struct Validations {
    runner: Runner,
    revisions: Mutex<HashMap<String, u32>>,
}

impl Validations {
    pub fn new(desk: Arc<TicketDesk>, admiral: Arc<AdmiralChannel>, tenant: Arc<dyn TenantServices>) -> Self {
        Validations { runner: Runner { desk, admiral, tenant }, revisions: Mutex::default() }
    }

    /// Starts the validation of the ticket `ticket_id`'s report on `trace_id`, the trace of what caused it, and
    /// returns the revision it sends.
    pub fn start(&self, trace_id: &str, ticket_id: &str) -> Result<u32, String> {
        let problem = self.runner.desk.problem(ticket_id).ok_or_else(|| "no such report from this Skipper".to_string())?;
        let revision = {
            let mut revisions = self.revisions.lock().unwrap();
            let revision = revisions.entry(ticket_id.to_string()).or_insert(0);
            *revision += 1;
            *revision
        };
        let runner = self.runner.clone();
        let (trace_id, ticket_id) = (trace_id.to_string(), ticket_id.to_string());
        tokio::spawn(async move { runner.run(&trace_id, &ticket_id, revision, problem).await });
        Ok(revision)
    }
}

/// The Admiral's request to re-run a report's reproduction: a validation of its own, on the request's trace.
impl Reproducer for Validations {
    fn reproduce(&self, trace_id: &str, report_id: &str) -> Result<u32, String> {
        self.start(trace_id, report_id)
    }
}
