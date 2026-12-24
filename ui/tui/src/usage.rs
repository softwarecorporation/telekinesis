//! Provider-reported activity for main, oracle and child requests. Not invoices.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures::{Stream, StreamExt};
use parking_lot::Mutex;
use rx4::cost::TokenUsage;
use rx4::provider::{Message, Provider, ProviderError, StreamEvent, StreamResult};
use serde::Serialize;

#[derive(Default, Serialize)]
struct Totals {
    role: String,
    provider: String,
    model: String,
    requests: usize,
    completed: usize,
    reported_usage: usize,
    input_tokens: usize,
    output_tokens: usize,
    cache_read_tokens: usize,
    cache_write_tokens: usize,
}

type RoleTotals = BTreeMap<(String, String, String), Totals>;

/// Shared by the host's role providers; one entry per actual stream request.
#[derive(Clone)]
pub struct UsageLedger {
    rows: Arc<Mutex<RoleTotals>>,
    persist: bool,
}

impl Default for UsageLedger {
    fn default() -> Self {
        Self {
            rows: Default::default(),
            persist: true,
        }
    }
}

impl UsageLedger {
    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "roles": self.rows.lock().values().collect::<Vec<_>>(),
            "cost_usd": null,
            "note": "Provider-reported tokens; missing usage is unknown, not zero. Process-local role totals. USD billing is unavailable."
        })
    }

    pub fn describe(&self) -> String {
        let rows = self.rows.lock();
        let mut text = String::from("Role usage (this process; provider-reported, not invoices):");
        for row in rows.values() {
            text.push_str(&format!(
                "\n{} {}/{}: {} requests, {} completed, usage {}/{}, {} in / {} out / {} cache-read / {} cache-write",
                row.role, row.provider, row.model, row.requests, row.completed,
                row.reported_usage, row.requests, row.input_tokens, row.output_tokens,
                row.cache_read_tokens, row.cache_write_tokens,
            ));
        }
        text.push_str(
            "\nUnreported tokens and USD cost are unknown; partial/failed requests are included.",
        );
        text
    }

    fn record(
        &self,
        role: &str,
        provider: &str,
        model: &str,
        usage: Option<TokenUsage>,
        completed: bool,
    ) {
        let mut rows = self.rows.lock();
        let row = rows
            .entry((role.into(), provider.into(), model.into()))
            .or_insert_with(|| Totals {
                role: role.into(),
                provider: provider.into(),
                model: model.into(),
                ..Totals::default()
            });
        row.requests += 1;
        row.completed += usize::from(completed);
        if let Some(usage) = usage {
            row.reported_usage += 1;
            row.input_tokens += usage.input_tokens;
            row.output_tokens += usage.output_tokens;
            row.cache_read_tokens += usage.cache_read_tokens;
            row.cache_write_tokens += usage.cache_write_tokens;
            // Serialize role writes in this host. A provider can emit several
            // cumulative snapshots, so recording each event would double-count.
            if self.persist {
                telekinesis_router::record_turn(
                    provider,
                    usage.input_tokens as u64,
                    usage.output_tokens as u64,
                    usage.cache_read_tokens as u64,
                    usage.cache_write_tokens as u64,
                );
            }
        }
    }

    pub(crate) fn provider(
        &self,
        inner: Arc<dyn Provider>,
        role: &'static str,
    ) -> Arc<dyn Provider> {
        Arc::new(MeteredProvider {
            inner,
            ledger: self.clone(),
            role,
        })
    }
}

struct MeteredProvider {
    inner: Arc<dyn Provider>,
    ledger: UsageLedger,
    role: &'static str,
}

#[async_trait::async_trait]
impl Provider for MeteredProvider {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn stream(
        &self,
        messages: &[Message],
        system: &Option<String>,
        model: &str,
        tools: &[serde_json::Value],
        effort: Option<&str>,
    ) -> Result<StreamResult, ProviderError> {
        // Rotary's spawn tool supplies a task but no worker system prompt.
        let worker_system;
        let system = if self.role == "child" {
            let prompt = crate::model_mode::WORKER_PROMPT;
            worker_system = Some(match system {
                Some(base) => format!("{base}\n\n{prompt}"),
                None => prompt.to_owned(),
            });
            &worker_system
        } else {
            system
        };
        match self
            .inner
            .stream(messages, system, model, tools, effort)
            .await
        {
            Ok(stream) => Ok(Box::new(MeteredStream {
                stream,
                ledger: self.ledger.clone(),
                role: self.role,
                provider: self.id().into(),
                model: model.into(),
                usage: None,
                recorded: false,
            })),
            Err(error) => {
                self.ledger.record(self.role, self.id(), model, None, false);
                Err(error)
            }
        }
    }
}

struct MeteredStream {
    stream: StreamResult,
    ledger: UsageLedger,
    role: &'static str,
    provider: String,
    model: String,
    usage: Option<TokenUsage>,
    recorded: bool,
}

impl MeteredStream {
    fn record(&mut self, completed: bool) {
        if !self.recorded {
            self.ledger.record(
                self.role,
                &self.provider,
                &self.model,
                self.usage,
                completed,
            );
            self.recorded = true;
        }
    }
}

impl Stream for MeteredStream {
    type Item = Result<StreamEvent, ProviderError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let event = self.stream.poll_next_unpin(cx);
        match &event {
            Poll::Ready(Some(Ok(StreamEvent::Usage(usage)))) => self.usage = Some(*usage),
            Poll::Ready(Some(Ok(StreamEvent::Done))) => self.record(true),
            Poll::Ready(None) | Poll::Ready(Some(Err(_))) => self.record(false),
            _ => {}
        }
        event
    }
}

impl Drop for MeteredStream {
    fn drop(&mut self) {
        self.record(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture;
    #[async_trait::async_trait]
    impl Provider for Fixture {
        fn id(&self) -> &str {
            "fixture"
        }
        fn name(&self) -> &str {
            "fixture"
        }
        async fn stream(
            &self,
            _: &[Message],
            _: &Option<String>,
            model: &str,
            _: &[serde_json::Value],
            _: Option<&str>,
        ) -> Result<StreamResult, ProviderError> {
            let usage = |output| {
                StreamEvent::Usage(TokenUsage {
                    input_tokens: 17,
                    output_tokens: output,
                    cache_read_tokens: 3,
                    cache_write_tokens: 5,
                })
            };
            let events = if model == "unknown" {
                vec![StreamEvent::Done]
            } else {
                vec![usage(0), usage(11), StreamEvent::Done]
            };
            Ok(Box::new(futures::stream::iter(events.into_iter().map(Ok))))
        }
    }

    #[tokio::test]
    async fn role_usage_counts_cumulative_snapshots_once_and_retains_interrupted_requests() {
        let ledger = UsageLedger {
            rows: Default::default(),
            persist: false,
        };
        let main = ledger.provider(Arc::new(Fixture), "main");
        let mut stream = main.stream(&[], &None, "known", &[], None).await.unwrap();
        while stream.next().await.is_some() {}
        drop(stream);
        let oracle = ledger.provider(Arc::new(Fixture), "oracle");
        let mut interrupted = oracle.stream(&[], &None, "known", &[], None).await.unwrap();
        interrupted.next().await.unwrap().unwrap();
        interrupted.next().await.unwrap().unwrap();
        drop(interrupted);
        let child = ledger.provider(Arc::new(Fixture), "child");
        let mut unknown = child
            .stream(&[], &None, "unknown", &[], None)
            .await
            .unwrap();
        while unknown.next().await.is_some() {}
        let snapshot = ledger.snapshot();
        let rows = snapshot["roles"].as_array().unwrap();
        let row = |role: &str| rows.iter().find(|r| r["role"] == role).unwrap();
        for role in ["main", "oracle"] {
            assert_eq!(row(role)["requests"], 1);
            assert_eq!(row(role)["input_tokens"], 17);
            assert_eq!(row(role)["output_tokens"], 11);
            assert_eq!(row(role)["cache_read_tokens"], 3);
            assert_eq!(row(role)["cache_write_tokens"], 5);
        }
        assert_eq!(row("main")["completed"], 1);
        assert_eq!(row("oracle")["completed"], 0);
        assert_eq!(row("child")["reported_usage"], 0);
        assert!(snapshot["cost_usd"].is_null());
    }
}
