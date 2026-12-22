//! Connecting Basecamp and Jira against a fake Launchpad, Atlassian and their APIs on
//! localhost.

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const PUBLIC_URL: &str = "https://hub.example.com/";
const CALLBACK: &str = "https://hub.example.com/trackers/callback";
const BASECAMP_ACCOUNT: u64 = 999_999_999;

/// Every token and app secret the fake hands out or the owner puts: none may reach a client.
const SECRETS: [&str; 10] = [
    "bc-access-1",
    "bc-access-2",
    "bc-refresh",
    "jira-access-1",
    "jira-access-2",
    "jira-refresh-1",
    "jira-refresh-2",
    "api-token-value",
    "bc-app-secret",
    "jira-app-secret",
];

/// A request the fake received.
#[derive(Debug, Clone)]
struct Request {
    method: String,
    target: String,
    head: String,
    body: String,
}

/// Launchpad, Basecamp, Atlassian's authorization server and its API gateway, all on one
/// localhost address.
struct Fake {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    refreshes: Arc<AtomicUsize>,
}

impl Fake {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let (kept, counted) = (Arc::clone(&requests), Arc::clone(&refreshes));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let request = read_request(&mut stream);
                kept.lock().unwrap().push(request.clone());
                let (status, body) = route(&request, &counted);
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        Self {
            base,
            requests,
            refreshes,
        }
    }

    fn endpoints(&self) -> Endpoints {
        Endpoints {
            launchpad: self.base.clone(),
            basecamp_api: self.base.clone(),
            atlassian_auth: self.base.clone(),
            atlassian_api: self.base.clone(),
        }
    }

    fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::SeqCst)
    }
}

fn route(request: &Request, refreshes: &AtomicUsize) -> (&'static str, String) {
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let query: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let bearer = |token: &str| {
        request
            .head
            .contains(&format!("authorization: Bearer {token}"))
    };
    let ok = |body: Value| ("200 OK", body.to_string());
    let refused = || {
        (
            "400 Bad Request",
            json!({"error": "invalid_grant"}).to_string(),
        )
    };
    let unauthorized = || ("401 Unauthorized", String::new());
    match (request.method.as_str(), path) {
        ("POST", "/authorization/token") => {
            if query.get("client_id").map(String::as_str) != Some("bc-app-id")
                || query.get("client_secret").map(String::as_str) != Some("bc-app-secret")
                || query.get("redirect_uri").map(String::as_str) != Some(CALLBACK)
            {
                return refused();
            }
            match query.get("type").map(String::as_str) {
                Some("web_server") if query.get("code").map(String::as_str) == Some("bc-code") => {
                    ok(json!({
                        "access_token": "bc-access-1",
                        "refresh_token": "bc-refresh",
                        "expires_in": 60,
                    }))
                }
                Some("refresh")
                    if query.get("refresh_token").map(String::as_str) == Some("bc-refresh") =>
                {
                    refreshes.fetch_add(1, Ordering::SeqCst);
                    ok(json!({ "access_token": "bc-access-2", "expires_in": 1_209_600 }))
                }
                _ => refused(),
            }
        }
        ("GET", "/authorization.json") if bearer("bc-access-1") => ok(json!({
            "identity": { "id": 1, "first_name": "Herder", "last_name": "Bot" },
            "accounts": [
                { "product": "campfire", "id": 1, "name": "Old chat" },
                { "product": "bc3", "id": BASECAMP_ACCOUNT, "name": "Acme" },
            ],
        })),
        ("GET", "/999999999/my/profile.json") if bearer("bc-access-1") => {
            ok(json!({ "id": 42, "name": "Herder Bot" }))
        }
        ("POST", "/oauth/token") => {
            let body: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
            if body["client_id"] != "jira-app-id" || body["client_secret"] != "jira-app-secret" {
                return refused();
            }
            match (body["grant_type"].as_str(), body["refresh_token"].as_str()) {
                (Some("authorization_code"), _)
                    if body["code"] == "jira-code" && body["redirect_uri"] == CALLBACK =>
                {
                    ok(json!({
                        "access_token": "jira-access-1",
                        "refresh_token": "jira-refresh-1",
                        "expires_in": 60,
                    }))
                }
                // Atlassian rotates refresh tokens: the new one expires soon again, and a
                // second refresh with it is refused, as a revoked grant is.
                (Some("refresh_token"), Some("jira-refresh-1")) => {
                    refreshes.fetch_add(1, Ordering::SeqCst);
                    ok(json!({
                        "access_token": "jira-access-2",
                        "refresh_token": "jira-refresh-2",
                        "expires_in": 60,
                    }))
                }
                _ => refused(),
            }
        }
        ("GET", "/oauth/token/accessible-resources") if bearer("jira-access-1") => ok(json!([
            { "id": "cloud-1", "url": "https://example.atlassian.net", "name": "example" },
        ])),
        ("GET", "/ex/jira/cloud-1/rest/api/3/myself") if bearer("jira-access-1") => {
            ok(json!({ "accountId": "acc-herder", "displayName": "herder" }))
        }
        ("GET", "/rest/api/3/myself") => {
            let basic =
                base64::engine::general_purpose::STANDARD.encode("bot@example.com:api-token-value");
            if request
                .head
                .contains(&format!("authorization: Basic {basic}"))
            {
                ok(json!({ "accountId": "acc-bot", "displayName": "herder bot" }))
            } else {
                unauthorized()
            }
        }
        _ => ("404 Not Found", "{}".into()),
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap().to_owned();
    let target = parts.next().unwrap().to_owned();
    let mut head = String::new();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        // Header names lowercased, values as sent.
        let (name, value) = header.split_once(':').unwrap();
        head.push_str(&format!("{}:{value}", name.to_ascii_lowercase()));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Request {
        method,
        target,
        head,
        body: String::from_utf8(body).unwrap(),
    }
}

/// A hub with a secrets key and its tracker sign-ins against `fake`.
struct Hub {
    _dir: tempfile::TempDir,
    store: Arc<Mutex<HubStore>>,
    key: Arc<SecretsKey>,
    trackers: Arc<Trackers>,
    /// Every answer a client got, to check none carries a token.
    answers: Mutex<Vec<String>>,
}

impl Hub {
    fn new(fake: &Fake) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            HubStore::open(dir.path().join("hub.db")).unwrap(),
        ));
        let key = Arc::new(SecretsKey::new(&[7; 32]));
        let trackers = Arc::new(Trackers::with_endpoints(
            Arc::clone(&store),
            Some(Arc::clone(&key)),
            fake.endpoints(),
        ));
        Self {
            _dir: dir,
            store,
            key,
            trackers,
            answers: Mutex::default(),
        }
    }

    fn put_secret(&self, set: &str, name: &str, value: &str) {
        let sealed = self
            .key
            .seal(set, name, &SecretValue::new(value).unwrap())
            .unwrap();
        let mut store = self.store.lock().unwrap();
        store.create_secret_set(set, Timestamp::now()).unwrap();
        assert!(
            store
                .put_secret(set, name, "", &sealed, Timestamp::now())
                .unwrap()
        );
    }

    fn put_apps(&self) {
        self.put_secret(SECRET_SET, "BASECAMP_CLIENT_ID", "bc-app-id");
        self.put_secret(SECRET_SET, "BASECAMP_CLIENT_SECRET", "bc-app-secret");
        self.put_secret(SECRET_SET, "JIRA_CLIENT_ID", "jira-app-id");
        self.put_secret(SECRET_SET, "JIRA_CLIENT_SECRET", "jira-app-secret");
    }

    async fn run(
        &self,
        person: &str,
        command: CommandBody,
        public_url: Option<&str>,
    ) -> Result<CommandResult, ErrorInfo> {
        let answer = self
            .trackers
            .command(
                PersonId::new(person),
                command,
                public_url.map(|url| url::Url::parse(url).unwrap()),
            )
            .await;
        let text = match &answer {
            Ok(result) => serde_json::to_string(result).unwrap(),
            Err(error) => serde_json::to_string(error).unwrap(),
        };
        self.answers.lock().unwrap().push(text);
        answer
    }

    /// Asks for the authorize address and returns its query.
    async fn authorize(
        &self,
        person: &str,
        tracker: Tracker,
        scope: ConnectionScope,
    ) -> HashMap<String, String> {
        let answer = self
            .run(
                person,
                CommandBody::ConnectTracker {
                    tracker,
                    scope,
                    auth: TrackerAuth::Oauth,
                },
                Some(PUBLIC_URL),
            )
            .await
            .unwrap();
        let CommandResult::TrackerAuthorize { url } = answer else {
            panic!("expected tracker_authorize, got {answer:?}");
        };
        url::Url::parse(&url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    async fn integration(&self, person: &str, tracker: Tracker) -> TrackerIntegration {
        match self
            .run(person, CommandBody::GetTrackerIntegration { tracker }, None)
            .await
            .unwrap()
        {
            CommandResult::TrackerIntegration { integration } => integration,
            other => panic!("expected tracker_integration, got {other:?}"),
        }
    }

    fn credential(&self, tracker: Tracker, scope: ConnectionScope, person: &str) -> Credential {
        match self
            .trackers
            .credential(tracker, scope, &PersonId::new(person))
        {
            Ok(credential) => credential,
            Err(error) => panic!("no credential: {error}"),
        }
    }

    fn secret_names(&self) -> Vec<String> {
        self.store
            .lock()
            .unwrap()
            .secrets()
            .unwrap()
            .into_iter()
            .map(|info| format!("{}/{}", info.set, info.name))
            .collect()
    }

    fn assert_no_token_reached_a_client(&self) {
        let answers = self.answers.lock().unwrap();
        assert!(!answers.is_empty());
        for answer in answers.iter() {
            for secret in SECRETS {
                assert!(
                    !answer.contains(secret),
                    "a client got {secret} in {answer}"
                );
            }
        }
    }
}

fn basecamp_token(credential: Credential) -> (u64, String) {
    match credential {
        Credential::Basecamp { account, token } => (account, token.expose().to_owned()),
        Credential::Jira(_) => panic!("expected a Basecamp credential"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn basecamp_connects_by_oauth_refreshes_and_disconnects() {
    let fake = Fake::start();
    let hub = Hub::new(&fake);
    let (tracker, scope, owner) = (Tracker::Basecamp, ConnectionScope::Project, "owner-1");
    let connect = CommandBody::ConnectTracker {
        tracker,
        scope,
        auth: TrackerAuth::Oauth,
    };

    // No OAuth app yet, and then no public address: the hub says what the owner must do.
    let refused = hub
        .run(owner, connect.clone(), Some(PUBLIC_URL))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Unsupported);
    assert!(refused.message.contains("BASECAMP_CLIENT_ID"));
    hub.put_apps();
    let refused = hub.run(owner, connect, None).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Unsupported);
    assert!(refused.message.contains("public"));

    // Authorize: the owner's app, the hub's callback and a state.
    let query = hub.authorize(owner, tracker, scope).await;
    assert_eq!(query["type"], "web_server");
    assert_eq!(query["client_id"], "bc-app-id");
    assert_eq!(query["redirect_uri"], CALLBACK);
    let state = &query["state"];
    assert!(state.len() >= 40);

    // A made-up state connects nothing; the right one does, once.
    assert!(hub.trackers.callback("state=forged&code=bc-code").is_err());
    let callback = format!("state={state}&code=bc-code");
    assert_eq!(hub.trackers.callback(&callback), Ok(Tracker::Basecamp));
    assert!(hub.trackers.callback(&callback).is_err());

    // Stored: the connection names the hub's own secret, which holds the tokens.
    let integration = hub.integration(owner, tracker).await;
    let connection = integration.project_connection.unwrap();
    assert_eq!(connection.method, ConnectionMethod::Oauth);
    assert_eq!(connection.account_name, "Herder Bot");
    assert_eq!(connection.site, "Acme");
    assert_eq!(connection.connected_by, PersonId::new(owner));
    assert_eq!(connection.error, None);
    assert!(integration.your_connection.is_none());
    let link = hub
        .store
        .lock()
        .unwrap()
        .tracker_link(tracker, scope, &PersonId::new(owner))
        .unwrap()
        .unwrap();
    assert_eq!(link.secret.to_string(), "trackers/BASECAMP_PROJECT_TOKENS");
    assert_eq!(link.account_id, "42");
    assert!(
        hub.secret_names()
            .contains(&"trackers/BASECAMP_PROJECT_TOKENS".to_owned())
    );

    // The access token expires within minutes, so the first credential refreshes it, and
    // the next uses the refreshed one. Anyone asks for the project connection.
    assert_eq!(fake.refreshes(), 0);
    let (account, token) = basecamp_token(hub.credential(tracker, scope, "someone"));
    assert_eq!((account, token.as_str()), (BASECAMP_ACCOUNT, "bc-access-2"));
    assert_eq!(fake.refreshes(), 1);
    let (_, token) = basecamp_token(hub.credential(tracker, scope, owner));
    assert_eq!(token, "bc-access-2");
    assert_eq!(fake.refreshes(), 1);

    // Disconnect: the connection and its tokens are gone.
    let answer = hub
        .run(
            owner,
            CommandBody::DisconnectTracker { tracker, scope },
            None,
        )
        .await
        .unwrap();
    let CommandResult::TrackerIntegration { integration } = answer else {
        panic!("expected tracker_integration");
    };
    assert!(integration.project_connection.is_none());
    assert!(
        !hub.secret_names()
            .contains(&"trackers/BASECAMP_PROJECT_TOKENS".to_owned())
    );
    assert!(matches!(
        hub.trackers
            .credential(tracker, scope, &PersonId::new(owner)),
        Err(Error::NotConnected(_))
    ));
    // Gone already is answered the same.
    hub.run(
        owner,
        CommandBody::DisconnectTracker { tracker, scope },
        None,
    )
    .await
    .unwrap();

    hub.assert_no_token_reached_a_client();
    // Only the token calls carried the app's secret; nothing carried it to Basecamp's API.
    for request in fake.requests.lock().unwrap().iter() {
        if !request.target.starts_with("/authorization/token") {
            assert!(!request.target.contains("bc-app-secret"));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn jira_connects_a_persons_own_account_and_a_refused_refresh_marks_it() {
    let fake = Fake::start();
    let hub = Hub::new(&fake);
    hub.put_apps();
    let (tracker, scope) = (Tracker::Jira, ConnectionScope::Yours);

    let query = hub.authorize("alice", tracker, scope).await;
    assert_eq!(query["audience"], "api.atlassian.com");
    assert_eq!(query["client_id"], "jira-app-id");
    assert!(query["scope"].contains("offline_access"));
    assert_eq!(query["redirect_uri"], CALLBACK);
    let callback = format!("state={}&code=jira-code", query["state"]);
    assert_eq!(hub.trackers.callback(&callback), Ok(Tracker::Jira));

    // The state was Alice's: the connection is hers, and Bob has none.
    let alice = hub.integration("alice", tracker).await;
    let connection = alice.your_connection.unwrap();
    assert_eq!(connection.site, "example.atlassian.net");
    assert_eq!(connection.account_name, "herder");
    assert!(alice.project_connection.is_none());
    assert!(
        hub.integration("bob", tracker)
            .await
            .your_connection
            .is_none()
    );
    assert!(matches!(
        hub.trackers
            .credential(tracker, scope, &PersonId::new("bob")),
        Err(Error::NotConnected(_))
    ));

    // A refresh: the cloud id from accessible-resources, and Atlassian's new refresh token.
    match hub.credential(tracker, scope, "alice") {
        Credential::Jira(jira::Auth::OAuth { cloud_id, token }) => {
            assert_eq!(cloud_id, "cloud-1");
            assert_eq!(token.expose(), "jira-access-2");
        }
        _ => panic!("expected a Jira OAuth credential"),
    }
    assert_eq!(fake.refreshes(), 1);

    // The next refresh, with the rotated token, is refused: the connection needs connecting.
    let refused = hub
        .trackers
        .credential(tracker, scope, &PersonId::new("alice"));
    let Err(Error::NeedsConnecting(why)) = refused else {
        panic!("expected the connection to need connecting");
    };
    assert!(why.contains("invalid_grant"));
    let error = hub
        .integration("alice", tracker)
        .await
        .your_connection
        .unwrap()
        .error
        .unwrap();
    assert!(error.contains("connect it again"));
    // It is not tried again until connected anew.
    assert!(matches!(
        hub.trackers
            .credential(tracker, scope, &PersonId::new("alice")),
        Err(Error::NeedsConnecting(_))
    ));
    let requests = fake.requests.lock().unwrap().len();
    let _ = hub
        .trackers
        .credential(tracker, scope, &PersonId::new("alice"));
    assert_eq!(fake.requests.lock().unwrap().len(), requests);

    hub.run(
        "alice",
        CommandBody::DisconnectTracker { tracker, scope },
        None,
    )
    .await
    .unwrap();
    assert!(
        !hub.secret_names()
            .iter()
            .any(|name| name.starts_with("trackers/JIRA_TOKENS_"))
    );
    hub.assert_no_token_reached_a_client();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jira_api_token_is_checked_then_kept_where_no_host_gets_it() {
    let fake = Fake::start();
    let hub = Hub::new(&fake);
    let connect = |set: Option<&str>, scope, tracker| CommandBody::ConnectTracker {
        tracker,
        scope,
        auth: TrackerAuth::ApiToken {
            site: fake.base.clone(),
            email: "bot@example.com".into(),
            secret: SecretRef {
                set: set.map(str::to_owned),
                name: "JIRA_TOKEN".into(),
            },
        },
    };
    let project = ConnectionScope::Project;

    let missing = hub
        .run("owner-1", connect(None, project, Tracker::Jira), None)
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    hub.put_secret("prod", "JIRA_TOKEN", "wrong-token");
    let rejected = hub
        .run("owner-1", connect(None, project, Tracker::Jira), None)
        .await
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::BadRequest);
    assert!(hub.secret_names().contains(&"prod/JIRA_TOKEN".to_owned()));
    for (scope, tracker) in [
        (ConnectionScope::Yours, Tracker::Jira),
        (project, Tracker::Basecamp),
    ] {
        let refused = hub
            .run("owner-1", connect(Some("prod"), scope, tracker), None)
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
    }

    hub.put_secret("prod", "JIRA_TOKEN", "api-token-value");
    let answer = hub
        .run(
            "owner-1",
            connect(Some("prod"), project, Tracker::Jira),
            None,
        )
        .await
        .unwrap();
    let CommandResult::TrackerIntegration { integration } = answer else {
        panic!("expected tracker_integration");
    };
    let connection = integration.project_connection.unwrap();
    assert_eq!(connection.method, ConnectionMethod::ApiToken);
    assert_eq!(connection.account_name, "herder bot");
    // The token moved out of `prod`, which hosts may be granted, into the hub's own set.
    assert_eq!(hub.secret_names(), vec!["trackers/JIRA_PROJECT_TOKENS"]);
    match hub.credential(Tracker::Jira, project, "owner-1") {
        Credential::Jira(jira::Auth::ApiToken { site, email, token }) => {
            assert_eq!(site, fake.base);
            assert_eq!(email, "bot@example.com");
            assert_eq!(token.expose(), "api-token-value");
        }
        _ => panic!("expected a Jira API token credential"),
    }
    hub.assert_no_token_reached_a_client();
}

#[test]
fn token_secrets_are_named_per_connection() {
    let alice = PersonId::new("0190c6f1-0000-7000-8000-000000000001");
    let name = tokens_name(Tracker::Basecamp, ConnectionScope::Yours, &alice);
    assert!(name.starts_with("BASECAMP_TOKENS_"));
    assert!(herder_protocol::is_valid_secret_name(&name));
    assert_ne!(
        name,
        tokens_name(
            Tracker::Basecamp,
            ConnectionScope::Yours,
            &PersonId::new("bob")
        )
    );
    assert_eq!(
        tokens_name(Tracker::Jira, ConnectionScope::Project, &alice),
        "JIRA_PROJECT_TOKENS"
    );
    assert_eq!(client_id_name(Tracker::Jira), "JIRA_CLIENT_ID");
    assert_eq!(
        client_secret_name(Tracker::Basecamp),
        "BASECAMP_CLIENT_SECRET"
    );
}
