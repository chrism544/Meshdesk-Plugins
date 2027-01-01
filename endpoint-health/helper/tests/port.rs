//! End to end: MeshDesk's real `HelperPort` (and a plain `ControlClient`, as the
//! precheck runner uses) against the kit `Server` running `EndpointHealth`, with
//! the real package. Temp dirs and 127.0.0.1 only.

use ed25519_dalek::SigningKey;
use endpoint_health_helper::endpoints::EndpointFile;
use endpoint_health_helper::health::{EndpointHealth, PLUGIN, info};
use endpoint_health_helper::identity::open_op_store;
use endpoint_health_helper::probe::Resolve;
use nodeterm_plugin_api::definition::OpStatus;
use nodeterm_plugin_api::trust::{PublisherKey, TrustStore, key_id};
use nodeterm_plugin_api::{ValidatedPlugin, build_package, load};
use nodeterm_plugin_host::Interpreter;
use nodeterm_plugin_host::helper::{
    Compatibility, HelperPort, MemoryPendingStore, NodeKey, PendingStore, Transport, negotiate,
    op_contract,
};
use nodeterm_plugin_wire::pipe::{PipeLink, current_session, current_user_sid, pipe_name};
use nodeterm_plugin_wire::server::{MemLink, MemOpStore, OpStore, Server, ServerOpts};
use nodeterm_plugin_wire::{
    ClientFrame, ControlClient, FrameBuf, Limits, Link, OpId, ReadyOutcome, ReadyResult, ReasonId,
    ReplyResult, ReplyStatus, Request, ResourceRef, ResourceSummary, decode_client,
};
use serde_json::{Map, Value};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

// ---- package ---------------------------------------------------------------

fn load_package() -> ValidatedPlugin {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let key = SigningKey::from_bytes(&[7; 32]);
    let zip = build_package(&root.join("package"), Some(&key));
    let public_key = key.verifying_key().to_bytes();
    let mut store = TrustStore::default();
    store.keys.insert(
        key_id(&public_key),
        PublisherKey {
            public_key,
            revoked: false,
        },
    );
    load(&zip, &store).unwrap_or_else(|e| panic!("package does not validate: {e}"))
}

// ---- fake resolver -----------------------------------------------------------

/// Resolves an IP literal to itself, after an optional hold and delay. Counts calls.
#[derive(Default)]
struct FakeResolve {
    calls: AtomicUsize,
    delay: Mutex<Duration>,
    held: Mutex<bool>,
    released: Condvar,
}

impl FakeResolve {
    fn new() -> Arc<FakeResolve> {
        Arc::new(FakeResolve::default())
    }
    fn with_delay(d: Duration) -> Arc<FakeResolve> {
        let r = FakeResolve::new();
        *r.delay.lock().unwrap() = d;
        r
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn hold(&self) {
        *self.held.lock().unwrap() = true;
    }
    fn release(&self) {
        *self.held.lock().unwrap() = false;
        self.released.notify_all();
    }
}

impl Resolve for FakeResolve {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut held = self.held.lock().unwrap();
        while *held {
            held = self.released.wait(held).unwrap();
        }
        drop(held);
        std::thread::sleep(*self.delay.lock().unwrap());
        let ip: IpAddr = host.parse().map_err(io::Error::other)?;
        Ok(vec![SocketAddr::new(ip, port)])
    }
}

// ---- rig ---------------------------------------------------------------------

/// A temp data dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        let d = std::env::temp_dir().join(format!("eh-port-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }
    fn endpoints(&self) -> EndpointFile {
        EndpointFile::load(&self.0.join("endpoints.json")).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const LONG_POLL: Duration = Duration::from_secs(3600);

fn start(
    dir: &TempDir,
    ops: &MemOpStore,
    installation: Uuid,
    resolver: &Arc<FakeResolve>,
    poll: Duration,
) -> (Server, EndpointHealth) {
    let mut kept = None;
    let resolver: Arc<dyn Resolve + Send + Sync> = resolver.clone();
    let server = Server::start(
        |e| {
            let h = EndpointHealth::new(e, dir.0.clone(), resolver, poll);
            kept = Some(h.clone());
            h
        },
        Box::new(ops.clone()) as Box<dyn OpStore>,
        installation,
        ServerOpts::default(),
    )
    .unwrap();
    (server, kept.unwrap())
}

/// Seed `endpoints.json` before the helper starts.
fn seed(dir: &TempDir, entries: &[(&str, &str)]) {
    let mut f = EndpointFile::default();
    for (n, a) in entries {
        f.add(n, a).unwrap();
    }
    f.save(&dir.0.join("endpoints.json")).unwrap();
}

fn listener() -> (TcpListener, String) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
    (l, a)
}

fn refused_address() -> String {
    let (l, a) = listener();
    drop(l);
    a
}

// ---- plain client --------------------------------------------------------------

fn client(server: &Server, package: &ValidatedPlugin) -> ControlClient<MemLink> {
    let mut c = ControlClient::connect(
        server.link(),
        "local",
        PLUGIN,
        Limits::default(),
        OpId(Uuid::new_v4()),
    )
    .unwrap();
    let (compat, contract) = negotiate(c.hello(), package);
    assert_eq!(compat, Compatibility::Compatible);
    c.set_contract(contract).unwrap();
    c
}

fn list(c: &mut ControlClient<MemLink>) -> Vec<ResourceSummary> {
    let body = Request::List {
        kind: "endpoint".into(),
        continuation: None,
    };
    let r = c.request(OpId(Uuid::new_v4()), false, None, body).unwrap();
    match r.result.clone() {
        Some(ReplyResult::Resources { resources, .. }) => resources,
        _ => panic!("not a list reply: {r:?}"),
    }
}

fn get(c: &mut ControlClient<MemLink>, r: &ResourceRef) -> ResourceSummary {
    let body = Request::Get {
        resource: r.clone(),
    };
    let reply = c.request(OpId(Uuid::new_v4()), false, None, body).unwrap();
    match reply.result.clone() {
        Some(ReplyResult::Resource(s)) => s,
        _ => panic!("not a get reply: {reply:?}"),
    }
}

fn ready(
    c: &mut ControlClient<MemLink>,
    resource: Option<ResourceRef>,
) -> (ReadyResult, Option<ReasonId>, Duration) {
    let body = Request::Ready {
        check: "reachable".into(),
        resource,
        params: Map::new(),
    };
    let t = Instant::now();
    let r = c.request(OpId(Uuid::new_v4()), false, None, body).unwrap();
    let took = t.elapsed();
    assert_eq!(r.status, ReplyStatus::Ok, "{r:?}");
    match r.result {
        Some(ReplyResult::Ready(res)) => (res, r.reason, took),
        other => panic!("not a ready reply: {other:?}"),
    }
}

fn names(all: &[ResourceSummary]) -> Vec<(&str, &str)> {
    all.iter()
        .map(|s| (s.name.as_str(), s.state.as_str()))
        .collect()
}

// ---- port ----------------------------------------------------------------------

/// A `MemLink` that keeps every frame core wrote.
struct Rec {
    inner: MemLink,
    frames: FrameBuf,
    sent: Arc<Mutex<Vec<ClientFrame>>>,
}

impl Link for Rec {
    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> io::Result<()> {
        self.frames.push(bytes).unwrap();
        while let Some(p) = self.frames.next_frame() {
            self.sent.lock().unwrap().push(decode_client(&p).unwrap());
        }
        self.inner.write_all(bytes, deadline)
    }
    fn read(&mut self, buf: &mut [u8], deadline: Instant) -> io::Result<usize> {
        self.inner.read(buf, deadline)
    }
}

type Port = HelperPort<Rec, MemoryPendingStore>;

fn local() -> Transport {
    Transport {
        machine: "local".into(),
        owner: "owner".into(),
    }
}

fn new_port(package: &ValidatedPlugin, store: &MemoryPendingStore) -> Port {
    let mut port = HelperPort::new(
        store.clone(),
        Box::new(Uuid::new_v4),
        Box::new(Instant::now),
    );
    port.set_grants(package.manifest().capabilities.iter().copied().collect());
    port
}

fn rec(server: &Server, sent: &Arc<Mutex<Vec<ClientFrame>>>) -> Rec {
    Rec {
        inner: server.link(),
        frames: FrameBuf::new(),
        sent: sent.clone(),
    }
}

fn attach(
    port: &mut Port,
    link: Rec,
    package: &ValidatedPlugin,
    host: Option<&mut Interpreter<'_>>,
) -> Compatibility {
    port.attach(link, &local(), package, Limits::default(), host)
        .unwrap()
}

fn new_host(package: &ValidatedPlugin) -> Interpreter<'_> {
    Interpreter::new(
        package,
        package.manifest().capabilities.iter().copied().collect(),
    )
}

fn open_node(host: &mut Interpreter<'_>, port: &mut Port, node: u64, name: &str, address: &str) {
    let mut fields = Map::new();
    fields.insert("name".into(), Value::String(name.into()));
    fields.insert("address".into(), Value::String(address.into()));
    host.open(node, "endpoint", fields).unwrap();
    port.bind_node(
        node,
        NodeKey {
            project: "project".into(),
            node: format!("node-{node}"),
        },
    );
}

fn drive(host: &mut Interpreter<'_>, port: &mut Port) {
    for _ in 0..100 {
        while host.has_work() {
            if let Some(d) = host.step(port) {
                port.dispatch(d, host).unwrap();
            }
        }
        if port.pump(host).unwrap().is_none() && !host.has_work() {
            return;
        }
    }
    panic!("drive did not settle");
}

fn act(host: &mut Interpreter<'_>, port: &mut Port, node: u64, action: &str) {
    host.action(node, action).unwrap();
    drive(host, port);
}

fn op_status(host: &Interpreter<'_>, node: u64) -> (Option<OpStatus>, Option<String>) {
    let s = host.display_status(node).unwrap();
    (s.op, s.op_reason.clone())
}

fn wait_until(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---- tests ---------------------------------------------------------------------

#[test]
fn contract_digests_match_package() {
    let package = load_package();
    let def = package.definition();
    let declared = &package.helper().expect("a helper block").operations;
    let mine = info();
    assert_eq!(mine.plugin, package.manifest().id.as_str());
    assert_eq!(mine.ops.len(), declared.len());
    for op in declared {
        let want = op_contract(def, op).expect("a contract");
        let got = mine
            .ops
            .iter()
            .find(|o| o.id == op.id)
            .unwrap_or_else(|| panic!("info() lacks {}", op.id));
        assert_eq!(got, &want);
        assert_eq!(got.digest_hex(), want.digest_hex());
    }

    let dir = TempDir::new();
    let ops = MemOpStore::new();
    let resolver = FakeResolve::new();
    let (server, _h) = start(&dir, &ops, Uuid::new_v4(), &resolver, LONG_POLL);
    let store = MemoryPendingStore::default();
    let mut port = new_port(&package, &store);
    let sent = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(
        attach(&mut port, rec(&server, &sent), &package, None),
        Compatibility::Compatible
    );
    let negotiated: Vec<&str> = port
        .contract()
        .unwrap()
        .ops
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        negotiated,
        ["add-endpoint", "list", "refresh", "remove-endpoint"]
    );
    assert_eq!(port.hello().unwrap().checks, ["reachable"]);
}

#[test]
fn add_list_refresh_remove_round_trip() {
    let package = load_package();
    let dir = TempDir::new();
    let ops = MemOpStore::new();
    let resolver = FakeResolve::new();
    let (server, _h) = start(&dir, &ops, Uuid::new_v4(), &resolver, LONG_POLL);
    let (_l, address) = listener();
    let store = MemoryPendingStore::default();
    let mut port = new_port(&package, &store);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut host = new_host(&package);
    open_node(&mut host, &mut port, 1, "web", &address);
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    drive(&mut host, &mut port);

    // Hold probes so the cached state is still `unknown` when listed.
    resolver.hold();
    act(&mut host, &mut port, 1, "add");
    assert_eq!(op_status(&host, 1), (Some(OpStatus::Succeeded), None));
    assert_eq!(dir.endpoints().endpoints.len(), 1);
    let mut c = client(&server, &package);
    let all = list(&mut c);
    assert_eq!(names(&all), [("web", "unknown")]);
    let web = all[0].resource.clone();

    // The port sees the new endpoint on its next sync; the node picks it.
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    host.choose_resource(1, "endpoint", &web.id.to_string())
        .unwrap();
    drive(&mut host, &mut port);
    act(&mut host, &mut port, 1, "refresh");
    assert_eq!(op_status(&host, 1), (Some(OpStatus::Succeeded), None));
    let before = resolver.calls();
    resolver.release();
    wait_until("the refresh probe", Duration::from_secs(5), || {
        resolver.calls() > before
    });
    wait_until("a resource event `up`", Duration::from_secs(5), || {
        drive(&mut host, &mut port);
        host.display_status(1).unwrap().resource.as_deref() == Some("up")
    });
    assert_eq!(host.state(1), Some("up"));
    assert_eq!(names(&list(&mut c)), [("web", "up")]);

    act(&mut host, &mut port, 1, "remove");
    assert_eq!(op_status(&host, 1), (Some(OpStatus::Succeeded), None));
    assert!(list(&mut c).is_empty());
    assert!(dir.endpoints().endpoints.is_empty());
    assert!(store.records().is_empty());
}

#[test]
fn invalid_add_fails_with_invalid_endpoint() {
    let package = load_package();
    let dir = TempDir::new();
    let ops = MemOpStore::new();
    let resolver = FakeResolve::new();
    let (server, _h) = start(&dir, &ops, Uuid::new_v4(), &resolver, LONG_POLL);
    let store = MemoryPendingStore::default();
    let mut port = new_port(&package, &store);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut host = new_host(&package);
    open_node(&mut host, &mut port, 1, "web", "no port here");
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    drive(&mut host, &mut port);

    act(&mut host, &mut port, 1, "add");
    assert_eq!(
        op_status(&host, 1),
        (Some(OpStatus::Failed), Some("invalid-endpoint".into()))
    );
    assert!(host.dialog_open(1, "request-problem"));
    assert!(dir.endpoints().endpoints.is_empty());
    assert!(list(&mut client(&server, &package)).is_empty());
    assert_eq!(resolver.calls(), 0);
}

#[test]
fn add_confirms_then_refuses_a_duplicate() {
    let package = load_package();
    let dir = TempDir::new();
    let ops = MemOpStore::new();
    let resolver = FakeResolve::new();
    let (server, _h) = start(&dir, &ops, Uuid::new_v4(), &resolver, LONG_POLL);
    let (_l, address) = listener();
    let store = MemoryPendingStore::default();
    let mut port = new_port(&package, &store);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut host = new_host(&package);
    open_node(&mut host, &mut port, 1, "web", &address);
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    drive(&mut host, &mut port);
    resolver.hold();

    // A successful add says so.
    act(&mut host, &mut port, 1, "add");
    assert_eq!(op_status(&host, 1), (Some(OpStatus::Succeeded), None));
    assert!(host.dialog_open(1, "endpoint-added"));
    assert!(!host.dialog_open(1, "request-problem"));

    // Adding the same endpoint again is refused and does not save a copy.
    act(&mut host, &mut port, 1, "add");
    assert_eq!(
        op_status(&host, 1),
        (Some(OpStatus::Failed), Some("duplicate-endpoint".into()))
    );
    assert!(host.dialog_open(1, "request-problem"));
    assert!(!host.dialog_open(1, "endpoint-added"));
    assert_eq!(dir.endpoints().endpoints.len(), 1);
    act(&mut host, &mut port, 1, "dismiss");
    assert!(!host.dialog_open(1, "request-problem"));

    // Dismissing the confirmation empties the Name and Address boxes.
    host.edit_field(1, "name", Value::String("second".into()))
        .unwrap();
    host.edit_field(1, "address", Value::String("127.0.0.1:9".into()))
        .unwrap();
    act(&mut host, &mut port, 1, "add");
    assert_eq!(op_status(&host, 1), (Some(OpStatus::Succeeded), None));
    assert!(host.dialog_open(1, "endpoint-added"));
    act(&mut host, &mut port, 1, "dismiss-added");
    assert!(!host.dialog_open(1, "endpoint-added"));
    let fields = host.fields(1).unwrap();
    for f in ["name", "address"] {
        assert!(
            fields
                .get(f)
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty(),
            "{f} was not cleared: {fields:?}"
        );
    }
    assert_eq!(dir.endpoints().endpoints.len(), 2);
    resolver.release();
}

#[test]
fn add_endpoint_killed_mid_op_never_duplicates() {
    let package = load_package();
    let dir = TempDir::new();
    let ops = MemOpStore::new();
    let installation = Uuid::new_v4();
    let resolver = FakeResolve::new();
    let (server, h) = start(&dir, &ops, installation, &resolver, LONG_POLL);
    let (_l, address) = listener();
    let store = MemoryPendingStore::default();
    let mut port = new_port(&package, &store);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut host = new_host(&package);
    open_node(&mut host, &mut port, 1, "web", &address);
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    drive(&mut host, &mut port);

    // The helper saves the endpoint, then "dies" before saving the op's final.
    h.die_after_write();
    act(&mut host, &mut port, 1, "add");
    let (status, _) = op_status(&host, 1);
    assert!(
        !matches!(status, Some(OpStatus::Succeeded | OpStatus::Failed)),
        "{status:?}"
    );
    assert_eq!(store.records().len(), 1, "the port holds the op pending");
    assert_eq!(dir.endpoints().endpoints.len(), 1);
    let frame = sent
        .lock()
        .unwrap()
        .iter()
        .find(|f| matches!(&f.body, Request::Invoke { op, .. } if op == "add-endpoint"))
        .cloned()
        .expect("the add-endpoint frame");

    // Restart on the same op store and data dir.
    drop(server);
    drop(h);
    let (server, _h) = start(&dir, &ops, installation, &resolver, LONG_POLL);
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    drive(&mut host, &mut port);
    assert_eq!(
        op_status(&host, 1),
        (Some(OpStatus::Failed), Some("outcome-uncertain".into()))
    );
    assert!(store.records().is_empty());
    let webs = |d: &TempDir| {
        d.endpoints()
            .endpoints
            .iter()
            .filter(|e| e.name == "web")
            .count()
    };
    assert_eq!(webs(&dir), 1);

    // A same-ID retry is answered from the table: `begin` never runs again.
    let mut c = client(&server, &package);
    let r = c
        .request(frame.op_id, true, frame.acceptance, frame.body.clone())
        .unwrap();
    assert_eq!(r.status, ReplyStatus::Failed, "{r:?}");
    assert_eq!(
        r.reason.as_ref().map(ReasonId::as_str),
        Some("outcome-uncertain")
    );
    assert_eq!(webs(&dir), 1);
    assert_eq!(dir.endpoints().endpoints.len(), 1);
    let all = list(&mut c);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, "web");
}

#[test]
fn list_answers_while_probe_hangs() {
    let package = load_package();
    let dir = TempDir::new();
    seed(&dir, &[("slow-dns", "10.255.255.1:22")]);
    let ops = MemOpStore::new();
    let resolver = FakeResolve::with_delay(Duration::from_secs(30));
    let (server, _h) = start(
        &dir,
        &ops,
        Uuid::new_v4(),
        &resolver,
        Duration::from_millis(50),
    );
    let mut c = client(&server, &package);
    // The poller's probe is stuck in the resolver.
    wait_until("the poller's probe", Duration::from_secs(5), || {
        resolver.calls() >= 1
    });

    let t = Instant::now();
    let all = list(&mut c);
    assert_eq!(names(&all), [("slow-dns", "unknown")]);
    let one = get(&mut c, &all[0].resource);
    assert_eq!(one.state.as_str(), "unknown");
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());

    let (res, reason, took) = ready(&mut c, Some(all[0].resource.clone()));
    assert_eq!(res.outcome, ReadyOutcome::Warn);
    assert_eq!(reason.as_ref().map(ReasonId::as_str), Some("dns-failed"));
    assert!(took < Duration::from_secs(7), "{took:?}");

    // Probes are serialised on the poller: one stuck resolver call at a time from
    // it, plus the one `ready` made, however many cycles have passed.
    assert!(resolver.calls() <= 3, "{}", resolver.calls());
    let t = Instant::now();
    assert_eq!(list(&mut c).len(), 1);
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
}

#[test]
fn reachable_outcomes() {
    let package = load_package();
    let dir = TempDir::new();
    let (_l, up) = listener();
    let refused = refused_address();
    seed(&dir, &[("up", &up), ("refused", &refused)]);
    let ops = MemOpStore::new();
    let resolver = FakeResolve::new();
    let (server, _h) = start(&dir, &ops, Uuid::new_v4(), &resolver, LONG_POLL);
    let mut c = client(&server, &package);
    let all = list(&mut c);
    let by_name = |n: &str| all.iter().find(|s| s.name == n).unwrap().resource.clone();
    let rows = |r: &ReadyResult| {
        assert!(r.detail.len() <= 3, "{:?}", r.detail);
        for row in &r.detail {
            row.check().unwrap();
        }
        r.detail
            .iter()
            .map(|d| (d.label.clone(), d.value.clone()))
            .collect::<Vec<_>>()
    };

    let (res, reason, _) = ready(&mut c, Some(by_name("up")));
    assert_eq!((res.outcome, reason), (ReadyOutcome::Ok, None));
    let d = rows(&res);
    assert_eq!(d[0], ("Endpoint".into(), "up".into()));
    assert_eq!(d[1], ("Address".into(), up.clone()));
    assert_eq!(d[2].0, "Result");
    assert!(d[2].1.starts_with("Connected in "), "{d:?}");
    assert!(d[2].1.ends_with(" ms"), "{d:?}");

    *resolver.delay.lock().unwrap() = Duration::from_millis(600);
    let (res, reason, _) = ready(&mut c, Some(by_name("up")));
    assert_eq!(res.outcome, ReadyOutcome::Confirm);
    assert_eq!(reason.as_ref().map(ReasonId::as_str), Some("slow"));
    rows(&res);
    *resolver.delay.lock().unwrap() = Duration::ZERO;

    let (res, reason, _) = ready(&mut c, Some(by_name("refused")));
    assert_eq!(res.outcome, ReadyOutcome::Warn);
    assert_eq!(reason.as_ref().map(ReasonId::as_str), Some("refused"));
    let d = rows(&res);
    assert_eq!(d[2], ("Result".into(), "Connection refused".into()));

    let gone = ResourceRef {
        kind: "endpoint".into(),
        id: Uuid::new_v4(),
        generation: Uuid::new_v4(),
    };
    let (res, reason, _) = ready(&mut c, Some(gone));
    assert_eq!(res.outcome, ReadyOutcome::Warn);
    assert_eq!(
        reason.as_ref().map(ReasonId::as_str),
        Some("not-found-or-forbidden")
    );
    rows(&res);
}

#[test]
fn poller_idles_without_clients() {
    let package = load_package();
    let dir = TempDir::new();
    let (_l, up) = listener();
    seed(&dir, &[("up", &up)]);
    let ops = MemOpStore::new();
    let resolver = FakeResolve::new();
    let poll = Duration::from_millis(50);
    let (server, _h) = start(&dir, &ops, Uuid::new_v4(), &resolver, poll);
    std::thread::sleep(poll * 3 + Duration::from_millis(100));
    assert_eq!(resolver.calls(), 0);

    let mut c = client(&server, &package);
    wait_until("a poll after Hello", Duration::from_secs(5), || {
        resolver.calls() >= 2
    });
    // The change to `up` arrives as an event; the cache follows.
    wait_until("the cache to show up", Duration::from_secs(5), || {
        names(&list(&mut c)) == [("up", "up")]
    });
}

/// A corrupt op table is set aside under a new installation ID, so a retry of an
/// operation granted by the old table is `expired`, and nothing re-runs.
#[test]
fn corrupt_op_store_rotates_installation() {
    let package = load_package();
    let dir = TempDir::new();
    let resolver = FakeResolve::new();
    let (_l, address) = listener();
    let start_on_disk = |installation: Uuid, store| {
        let resolver: Arc<dyn Resolve + Send + Sync> = resolver.clone();
        Server::start(
            |e| EndpointHealth::new(e, dir.0.clone(), resolver, LONG_POLL),
            Box::new(store) as Box<dyn OpStore>,
            installation,
            ServerOpts::default(),
        )
        .unwrap()
    };

    // A real add, durable on disk.
    let (store, old) = open_op_store(&dir.0).unwrap();
    let server = start_on_disk(old, store);
    let port_store = MemoryPendingStore::default();
    let mut port = new_port(&package, &port_store);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut host = new_host(&package);
    open_node(&mut host, &mut port, 1, "web", &address);
    attach(&mut port, rec(&server, &sent), &package, Some(&mut host));
    drive(&mut host, &mut port);
    act(&mut host, &mut port, 1, "add");
    assert_eq!(op_status(&host, 1), (Some(OpStatus::Succeeded), None));
    let frame = sent
        .lock()
        .unwrap()
        .iter()
        .find(|f| matches!(&f.body, Request::Invoke { op, .. } if op == "add-endpoint"))
        .cloned()
        .expect("the add-endpoint frame");
    drop(server);
    assert_eq!(dir.endpoints().endpoints.len(), 1);

    // The table is damaged; the next start sets it aside under a new ID.
    std::fs::write(dir.0.join("ops.json"), b"garbage").unwrap();
    let (store, new) = open_op_store(&dir.0).unwrap();
    assert_ne!(old, new);
    assert!(std::fs::read_dir(&dir.0).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("ops.json.corrupt-")
    }));
    let server = start_on_disk(new, store);
    let mut c = client(&server, &package);
    assert_eq!(c.hello().helper, new);
    let r = c
        .request(frame.op_id, true, frame.acceptance, frame.body.clone())
        .unwrap();
    assert_eq!(r.status, ReplyStatus::Expired, "{r:?}");
    assert_eq!(dir.endpoints().endpoints.len(), 1, "nothing ran again");
}

/// Against a helper already serving on this user's pipe (start the exe by hand).
/// Run with `cargo test --test port -- --ignored live_pipe_hello`.
#[test]
#[ignore = "needs a running endpoint-health.exe"]
fn live_pipe_hello() {
    let sid = current_user_sid().unwrap();
    let name = pipe_name("endpoint-health", &sid, current_session().unwrap());
    let link = PipeLink::connect(&name).expect("is endpoint-health.exe running?");
    let c = ControlClient::connect(
        link,
        "local",
        PLUGIN,
        Limits::default(),
        OpId(Uuid::new_v4()),
    )
    .unwrap();
    assert_eq!(c.hello().plugin, PLUGIN);
}
