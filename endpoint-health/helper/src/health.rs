//! The Endpoint health helper on MeshDesk's helper kit.
//!
//! `list` and `get` answer from a cache and never touch the network. Probes run
//! only off the kit's request path: one at a time on the poller thread, or one per
//! `ready` call on its own thread.

use crate::endpoints::{Endpoint, EndpointFile, reason};
use crate::probe::{ProbeResult, Resolve, probe, state_of};
use nodeterm_plugin_wire::contract::{ArgContract, ArgKind};
use nodeterm_plugin_wire::server::{Begin, Emitter, Helper, HelperInfo, Outcome};
use nodeterm_plugin_wire::{
    OpContract, OpId, PreviewRow, ReadyOutcome, ReadyResult, ReasonId, ResourceRef,
    ResourceSummary, StateId,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const PLUGIN: &str = "com.meshdesk.endpoint-health";
pub const KIND: &str = "endpoint";
pub const CHECK: &str = "reachable";
/// The kind's states; the first is the fallback the kit uses.
const STATES: [&str; 4] = ["unknown", "up", "degraded", "down"];
const REASONS: [&str; 7] = [
    "dns-failed",
    "refused",
    "timed-out",
    "slow",
    "invalid-endpoint",
    "endpoint-limit",
    "duplicate-endpoint",
];
/// plugin-api's cap on a text field (`MAX_TEXT_FIELD`), which core puts in a
/// text arg's contract.
const MAX_TEXT_ARG: u32 = 256;
/// With no client, the poller looks again this often (or every `poll`, if shorter).
const IDLE_CHECK: Duration = Duration::from_secs(1);
/// `ready` answers this long before its deadline.
const READY_MARGIN: Duration = Duration::from_millis(100);
/// Preview text cap (bytes), as the kit checks it.
const MAX_ROW_TEXT: usize = 128;

fn sid(s: &str) -> StateId {
    StateId::new(s).expect("fixed state IDs are valid")
}

fn text_arg(id: &str) -> ArgContract {
    ArgContract {
        id: id.into(),
        kind: ArgKind::Text,
        required: false,
        pattern: None,
        values: Vec::new(),
        max_len: Some(MAX_TEXT_ARG),
    }
}

fn op(id: &str, durable: bool, target: bool, args: Vec<ArgContract>) -> OpContract {
    OpContract {
        id: id.into(),
        durable,
        target: target.then(|| KIND.to_owned()),
        feature: None,
        args,
    }
}

/// What this helper offers. The op contracts match `package/plugin.json`.
pub fn info() -> HelperInfo {
    HelperInfo {
        plugin: PLUGIN.into(),
        ops: vec![
            op("refresh", false, true, vec![]),
            op(
                "add-endpoint",
                true,
                false,
                vec![text_arg("name"), text_arg("address")],
            ),
            op("remove-endpoint", true, true, vec![]),
            op("list", false, false, vec![]),
        ],
        states: [(KIND.to_owned(), STATES.iter().map(|s| sid(s)).collect())].into(),
        reasons: REASONS.iter().map(|r| reason(r)).collect(),
        waits: vec![],
        checks: vec![CHECK.into()],
        features: vec![],
    }
}

fn not_found() -> ReasonId {
    reason("not-found-or-forbidden")
}

fn resource_ref(e: &Endpoint) -> ResourceRef {
    ResourceRef {
        kind: KIND.into(),
        id: e.id,
        generation: e.generation,
    }
}

fn address(e: &Endpoint) -> String {
    if e.host.contains(':') {
        format!("[{}]:{}", e.host, e.port)
    } else {
        format!("{}:{}", e.host, e.port)
    }
}

/// Preview text: control and bidi characters become U+FFFD, then the text is cut
/// to 128 bytes on a character boundary.
fn plain(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let unsafe_char = c.is_control()
            || matches!(c,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        let c = if unsafe_char { '\u{FFFD}' } else { c };
        if out.len() + c.len_utf8() > MAX_ROW_TEXT {
            break;
        }
        out.push(c);
    }
    out
}

struct St {
    file: EndpointFile,
    /// Endpoint ID to its last probed state; absent means `unknown`.
    cache: HashMap<Uuid, &'static str>,
    /// Endpoints to probe next, each at most once.
    queue: VecDeque<Uuid>,
    /// False when `endpoints.json` could not be read: then nothing writes it.
    writable: bool,
}

struct Shared {
    emitter: Emitter,
    path: PathBuf,
    resolver: Arc<dyn Resolve + Send + Sync>,
    poll: Duration,
    st: Mutex<St>,
    /// Signalled when a probe is queued.
    wake: Condvar,
    die_after_write: AtomicBool,
}

/// The helper. Clones share one state; the poller thread stops once every clone
/// is dropped (after the probe it is running, if any).
#[derive(Clone)]
pub struct EndpointHealth {
    shared: Arc<Shared>,
}

impl EndpointHealth {
    /// Loads `<data>/endpoints.json` (every endpoint starts `unknown`) and starts
    /// the poller, which probes every endpoint every `poll` while a client is
    /// connected.
    pub fn new(
        emitter: Emitter,
        data: PathBuf,
        resolver: Arc<dyn Resolve + Send + Sync>,
        poll: Duration,
    ) -> EndpointHealth {
        let path = data.join("endpoints.json");
        let (file, writable) = match EndpointFile::load(&path) {
            Ok(f) => (f, true),
            Err(e) => {
                eprintln!("endpoint-health: cannot read {}: {e}", path.display());
                (EndpointFile::default(), false)
            }
        };
        let shared = Arc::new(Shared {
            emitter,
            path,
            resolver,
            poll,
            st: Mutex::new(St {
                file,
                cache: HashMap::new(),
                queue: VecDeque::new(),
                writable,
            }),
            wake: Condvar::new(),
            die_after_write: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("endpoint-health-poller".into())
            .spawn(move || poller(weak))
            .expect("spawn the poller thread");
        EndpointHealth { shared }
    }

    /// Test hook: the next `add-endpoint` saves `endpoints.json` and then returns
    /// `Begin::Pending` without finishing, as if the process died before the kit
    /// saved the op's final.
    #[doc(hidden)]
    pub fn die_after_write(&self) {
        self.shared.die_after_write.store(true, Ordering::SeqCst);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn summary(st: &St, e: &Endpoint) -> ResourceSummary {
        ResourceSummary {
            resource: resource_ref(e),
            name: e.name.clone(),
            state: sid(st.cache.get(&e.id).copied().unwrap_or("unknown")),
        }
    }

    fn find<'a>(st: &'a St, r: &ResourceRef) -> Option<&'a Endpoint> {
        if r.kind != KIND {
            return None;
        }
        st.file
            .endpoints
            .iter()
            .find(|e| e.id == r.id && e.generation == r.generation)
    }

    fn enqueue(&self, st: &mut St, id: Uuid) {
        if !st.queue.contains(&id) {
            st.queue.push_back(id);
        }
        self.wake.notify_all();
    }

    /// The next endpoint to probe: a queued one first, then the rest of the
    /// current cycle. Starts a cycle when one is due and a client is connected.
    /// Waits at most once (bounded by [`IDLE_CHECK`]) and may return `None`.
    fn next_job(&self, cycle: &mut VecDeque<Uuid>, due: &mut Option<Instant>) -> Option<Uuid> {
        let mut st = self.lock();
        for waited in [false, true] {
            if let Some(id) = st.queue.pop_front() {
                return Some(id);
            }
            if let Some(id) = cycle.pop_front() {
                return Some(id);
            }
            if self.emitter.clients() == 0 {
                // Polling resumes at once when a client connects.
                *due = None;
                cycle.clear();
            } else if due.is_none_or(|t| Instant::now() >= t) {
                *due = Some(Instant::now() + self.poll);
                cycle.extend(st.file.endpoints.iter().map(|e| e.id));
                if let Some(id) = cycle.pop_front() {
                    return Some(id);
                }
            }
            if waited {
                break;
            }
            let mut wait = self.poll.min(IDLE_CHECK);
            if let Some(t) = *due {
                wait = wait.min(t.saturating_duration_since(Instant::now()));
            }
            st = self
                .wake
                .wait_timeout(st, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        None
    }

    /// Probe one endpoint (no lock held while probing); on a change, update the
    /// cache and send a `resource` event.
    fn probe_one(&self, id: Uuid) {
        let Some(ep) = self
            .lock()
            .file
            .endpoints
            .iter()
            .find(|e| e.id == id)
            .cloned()
        else {
            return;
        };
        let new = state_of(&probe(&ep.host, ep.port, &self.resolver));
        let mut st = self.lock();
        let still = st
            .file
            .endpoints
            .iter()
            .any(|e| e.id == id && e.generation == ep.generation);
        if still && st.cache.insert(id, new) != Some(new) {
            // The emitter never calls back into the helper, so this is safe under our lock.
            self.emitter.resource(resource_ref(&ep), sid(new));
        }
    }
}

/// Probes one endpoint at a time, so a hung resolver can never pile up probe
/// threads. Holds the helper only while waiting or probing.
fn poller(weak: Weak<Shared>) {
    let mut cycle = VecDeque::new();
    let mut due = None;
    loop {
        let Some(sh) = weak.upgrade() else { return };
        if let Some(id) = sh.next_job(&mut cycle, &mut due) {
            sh.probe_one(id);
        }
    }
}

fn arg<'a>(args: &'a Map<String, Value>, id: &str) -> &'a str {
    args.get(id).and_then(Value::as_str).unwrap_or("")
}

impl Helper for EndpointHealth {
    fn info(&self) -> HelperInfo {
        info()
    }

    fn list(&self, kind: &str) -> Vec<ResourceSummary> {
        if kind != KIND {
            return Vec::new();
        }
        let st = self.shared.lock();
        st.file
            .endpoints
            .iter()
            .map(|e| Shared::summary(&st, e))
            .collect()
    }

    fn get(&self, r: &ResourceRef) -> Option<ResourceSummary> {
        let st = self.shared.lock();
        Shared::find(&st, r).map(|e| Shared::summary(&st, e))
    }

    fn invoke_now(
        &self,
        op: &str,
        target: Option<&ResourceRef>,
        _args: &Map<String, Value>,
    ) -> Result<Option<StateId>, ReasonId> {
        match op {
            "list" => Ok(None),
            "refresh" => {
                let mut st = self.shared.lock();
                let e = target
                    .and_then(|t| Shared::find(&st, t))
                    .cloned()
                    .ok_or_else(not_found)?;
                let state = Shared::summary(&st, &e).state;
                self.shared.enqueue(&mut st, e.id);
                Ok(Some(state))
            }
            _ => Err(not_found()),
        }
    }

    fn begin(
        &self,
        _op_id: OpId,
        op: &str,
        target: Option<&ResourceRef>,
        args: &Map<String, Value>,
    ) -> Begin {
        let failed = |reason| {
            Begin::Done(Outcome::Failed {
                state: None,
                reason,
            })
        };
        let sh = &self.shared;
        let mut st = sh.lock();
        if !st.writable {
            return failed(reason("store-write-failed"));
        }
        match op {
            "add-endpoint" => {
                let mut next = st.file.clone();
                let ep = match next.add(arg(args, "name"), arg(args, "address")) {
                    Ok(ep) => ep,
                    Err(r) => return failed(r),
                };
                if next.save(&sh.path).is_err() {
                    return failed(reason("store-write-failed"));
                }
                st.file = next;
                if sh.die_after_write.swap(false, Ordering::SeqCst) {
                    return Begin::Pending;
                }
                st.cache.remove(&ep.id);
                sh.enqueue(&mut st, ep.id);
                Begin::Done(Outcome::Succeeded {
                    state: Some(sid("unknown")),
                })
            }
            "remove-endpoint" => {
                let Some(id) = target.and_then(|t| Shared::find(&st, t)).map(|e| e.id) else {
                    return failed(not_found());
                };
                let mut next = st.file.clone();
                next.endpoints.retain(|e| e.id != id);
                if next.save(&sh.path).is_err() {
                    return failed(reason("store-write-failed"));
                }
                st.file = next;
                st.cache.remove(&id);
                st.queue.retain(|q| *q != id);
                Begin::Done(Outcome::Succeeded { state: None })
            }
            _ => failed(not_found()),
        }
    }

    fn cancel(&self, _op_id: OpId) -> bool {
        false
    }

    fn ready(
        &self,
        check: &str,
        resource: Option<&ResourceRef>,
        _params: &Map<String, Value>,
        deadline: Instant,
    ) -> (ReadyResult, Option<ReasonId>) {
        let ep = (check == CHECK)
            .then(|| resource.and_then(|r| Shared::find(&self.shared.lock(), r).cloned()))
            .flatten();
        let Some(ep) = ep else {
            let r = ReadyResult {
                outcome: ReadyOutcome::Warn,
                detail: vec![],
            };
            return (r, Some(not_found()));
        };
        // One fresh probe, on its own thread so the answer keeps the deadline even
        // if the probe overruns (it stops by itself within its budget).
        let (tx, rx) = mpsc::channel();
        let resolver = Arc::clone(&self.shared.resolver);
        let (host, port) = (ep.host.clone(), ep.port);
        let _ = std::thread::Builder::new()
            .name("endpoint-health-ready".into())
            .spawn(move || {
                let _ = tx.send(probe(&host, port, &resolver));
            });
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(READY_MARGIN);
        let result = rx
            .recv_timeout(wait)
            .unwrap_or_else(|_| ProbeResult::Down(reason("timed-out")));
        let (outcome, why, text) = match &result {
            ProbeResult::Up { ms } => (ReadyOutcome::Ok, None, format!("Connected in {ms} ms")),
            ProbeResult::Degraded { ms } => (
                ReadyOutcome::Confirm,
                Some(reason("slow")),
                format!("Connected in {ms} ms"),
            ),
            ProbeResult::Down(r) => {
                let text = match r.as_str() {
                    "refused" => "Connection refused",
                    "dns-failed" => "Name not found",
                    _ => "Timed out after 3 s",
                };
                (ReadyOutcome::Warn, Some(r.clone()), text.to_owned())
            }
        };
        let row = |label: &str, value: &str| PreviewRow {
            label: label.into(),
            value: plain(value),
        };
        let detail = vec![
            row("Endpoint", &ep.name),
            row("Address", &address(&ep)),
            row("Result", &text),
        ];
        (ReadyResult { outcome, detail }, why)
    }

    fn resume(&self, _op_id: OpId, _op: &str) -> Option<Outcome> {
        // Add and remove finish inside `begin`, so a row left pending means the
        // process died between saving `endpoints.json` and saving the final. The
        // write may or may not have happened; never run it again.
        Some(Outcome::Failed {
            state: None,
            reason: reason("outcome-uncertain"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_neutralises_and_cuts() {
        assert_eq!(plain("a\u{202E}b\nc"), "a\u{FFFD}b\u{FFFD}c");
        let long = "é".repeat(100);
        let cut = plain(&long);
        assert!(cut.len() <= MAX_ROW_TEXT);
        assert_eq!(cut, "é".repeat(64));
        let row = PreviewRow {
            label: "Endpoint".into(),
            value: plain(&format!("{}\u{2066}", "x".repeat(200))),
        };
        row.check().unwrap();
    }

    #[test]
    fn address_brackets_ipv6() {
        let mut f = EndpointFile::default();
        let v6 = f.add("a", "[::1]:22").unwrap();
        let v4 = f.add("b", "10.0.0.1:80").unwrap();
        assert_eq!(address(&v6), "[::1]:22");
        assert_eq!(address(&v4), "10.0.0.1:80");
    }
}
