//! Contract tests: every message round-trips through serde, matches the committed JSON Schema,
//! and the committed schema matches the Rust types.

use std::collections::BTreeSet;
use std::path::PathBuf;

use herder_protocol::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[path = "protocol/bot_agents.rs"]
mod bot_agents;
#[path = "protocol/hub_sessions.rs"]
mod hub_sessions;
#[path = "protocol/personal_agent.rs"]
mod personal_agent;
#[path = "protocol/placement.rs"]
mod placement;
#[path = "protocol/schedules.rs"]
mod schedules;

fn remote_access_settings() -> RemoteAccessSettings {
    RemoteAccessSettings {
        wireguard: Some(WireGuardSettings {
            port: DEFAULT_WIREGUARD_PORT,
            endpoint: "home.example.net:51900".into(),
        }),
        cloudflare: Some(CloudflareSettings {
            account_id: "023e105f4ecef8ad9ca31a8372d0c353".into(),
            api_token: "herder/CLOUDFLARE_API_TOKEN".parse().unwrap(),
            relay: true,
            tunnel_hostname: Some("hub.example.com".into()),
        }),
    }
}

fn web_artifact_settings() -> WebArtifactSettings {
    WebArtifactSettings {
        enabled: true,
        listen: Some("127.0.0.1:8080".into()),
        public_url: Some("https://artifacts.example.com".into()),
        retention_days: Some(365),
        storage: WebArtifactStorage::S3 {
            bucket: "herder-artifacts".into(),
            endpoint: Some("https://0123456789abcdef.r2.cloudflarestorage.com".into()),
            region: Some("auto".into()),
            path_style: true,
        },
    }
}

/// The hub's WireGuard must not default to a port a cluster's network plugin or a common
/// WireGuard setup holds on the nodes: k3s's ServiceLB makes it a host port on every node.
#[test]
fn default_wireguard_port_is_clear_of_cni_ports() {
    // 51820/51821: WireGuard's usual, flannel's wireguard backend (IPv4/IPv6), Calico.
    // 51871: Cilium's WireGuard encryption.
    for taken in [51820, 51821, 51871] {
        assert_ne!(DEFAULT_WIREGUARD_PORT, taken);
    }
}

fn relay_grant() -> RelayGrant {
    RelayGrant {
        url: "https://herder-relay.example.workers.dev".into(),
        token: "v1.eyJzdWIiOiIwMUo5REVWSUNFIiwia2luZCI6ImNsaWVudCIsImV4cCI6MTc5NjAwMDAwMH0.\
                c2lnbmF0dXJl"
            .into(),
        expires_at: at(),
    }
}

fn at() -> Timestamp {
    "2026-10-02T12:00:00Z".parse().unwrap()
}

fn event(seq: Seq, by: Option<&str>, body: EventBody) -> ServerMessage {
    ServerMessage::Event(Event {
        session_id: SessionId::new("01J9SESSION"),
        seq,
        at: at(),
        by: by.map(UserId::new),
        body,
    })
}

fn item(body: ItemBody) -> Item {
    Item {
        agent_message: None,
        follow_up: None,
        parent_call_id: None,
        id: ItemId::new("01J9ITEM"),
        turn_id: TurnId::new("01J9TURN"),
        body,
    }
}

fn pr(state: PrState, ci: CiStatus, review: ReviewStatus, mergeable: Mergeable) -> PullRequest {
    PullRequest {
        number: 42,
        url: "https://github.com/herder-sh/herder/pull/42".into(),
        title: "Add protocol".into(),
        head_branch: Some("p0-2-protocol".into()),
        head_sha: None,
        unresolved_threads: None,
        state,
        ci,
        review,
        mergeable,
    }
}

fn thread() -> ThreadLink {
    ThreadLink {
        kind: BotKind::Slack,
        bot_id: BotId::new("trash-can"),
        channel_id: "C012AB3CD".into(),
        thread_id: "1730000000.000100".into(),
        url: Some("https://acme.slack.com/archives/C012AB3CD/p1730000000000100".into()),
    }
}

/// A Slack bot with every field set.
fn slack_bot() -> Bot {
    Bot {
        bot_id: BotId::new("trash-can"),
        kind: BotKind::Slack,
        name: "trash-can".into(),
        token: "slack/BOT_TOKEN".parse().unwrap(),
        app_token: Some("slack/APP_TOKEN".parse().unwrap()),
        allow: vec![BotUser {
            external_user_id: "U012AB3CD".into(),
            display_name: "Ada".into(),
            dm: true,
            channels: true,
            approve: true,
            notify: false,
            owner: true,
            user_id: Some(UserId::new("01J9OWNER")),
        }],
        defaults: BotDefaults {
            project_id: Some(ProjectId::new("github.com/herder-sh/herder")),
            provider: Some(Provider::Claude),
            account_ids: vec![AccountId::new("claude-main")],
            model: Some("opus".into()),
            permission_mode: Some(PermissionMode::Ask),
        },
        channel_bindings: vec![ChannelBinding {
            channel_id: "C012AB3CD".into(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
        }],
        instructions: Some("Answer in British English.".into()),
    }
}

/// A Telegram bot with only what it needs.
fn telegram_bot() -> Bot {
    Bot {
        bot_id: BotId::new("tg"),
        kind: BotKind::Telegram,
        name: "herder".into(),
        token: "TELEGRAM_TOKEN".parse().unwrap(),
        app_token: None,
        allow: Vec::new(),
        defaults: BotDefaults::default(),
        channel_bindings: Vec::new(),
        instructions: None,
    }
}

fn assertion() -> PasskeyAssertion {
    PasskeyAssertion {
        id: "Y3JlZA".into(),
        raw_id: "Y3JlZA".into(),
        response: AssertionResponse {
            client_data_json: "e30".into(),
            authenticator_data: "YXV0aA".into(),
            signature: "c2ln".into(),
            user_handle: Some("AZOq8nYbd1CnA0p0V0f1Rw".into()),
        },
        kind: "public-key".into(),
    }
}

fn passkey_key() -> PasskeyKey {
    PasskeyKey {
        credential_id: "Y3JlZA".into(),
        public_key: "pQECAyYgASFYIA".into(),
        aaguid: Some("bada5566-a7aa-401f-bd96-45619a55120d".into()),
        added_at: Some("2026-10-03T12:00:00Z".parse().unwrap()),
    }
}

fn person_id() -> PersonId {
    PersonId::new("0193aaf2-761b-7750-a703-4a745747f547")
}

fn command(body: CommandBody) -> ClientMessage {
    ClientMessage::Command(Command {
        id: CommandId::new("01J9COMMAND"),
        body,
        trace: None,
    })
}

/// One message per variant of every client-sent type, and every value of its enums.
fn client_fixtures() -> Vec<ClientMessage> {
    let session_id = || SessionId::new("01J9SESSION");
    let terminal_id = || TerminalId::new("01J9TERMINAL");
    let mut messages = vec![
        ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "herder-tui/0.0.0".into(),
            resume: vec![Cursor {
                session_id: session_id(),
                after_seq: 7,
            }],
            pairing_code: None,
            sign_in: false,
            passkey: false,
            deflate: false,
        }),
        ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "herder-ios/0.0.0".into(),
            resume: Vec::new(),
            pairing_code: Some("ABCDE-FGHJK".into()),
            sign_in: false,
            passkey: false,
            deflate: false,
        }),
        ClientMessage::Hello(ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client: "herder-ios/0.7.0".into(),
            resume: Vec::new(),
            pairing_code: None,
            sign_in: true,
            passkey: true,
            deflate: true,
        }),
        ClientMessage::SignIn(SignIn::Passkey {
            assertion: assertion(),
        }),
        ClientMessage::SignIn(SignIn::ClaimOwnership {
            devices: Vec::new(),
            code: "K7Q-4PD".into(),
            person: NewPerson {
                name: "Tomas".into(),
                passkey: PersonPasskey::Register {
                    registration: PasskeyRegistration {
                        id: "Y3JlZA".into(),
                        raw_id: "Y3JlZA".into(),
                        response: RegistrationResponse {
                            client_data_json: "e30".into(),
                            attestation_object: "o2NmbXQ".into(),
                        },
                        kind: "public-key".into(),
                    },
                },
            },
        }),
        ClientMessage::SignIn(SignIn::AcceptInvite {
            invite: "ABCDE-FGHJK-MNPQR-STVWX".into(),
            person: NewPerson {
                name: "Sam".into(),
                passkey: PersonPasskey::Existing {
                    person_id: person_id(),
                    key: passkey_key(),
                    assertion: assertion(),
                },
            },
        }),
        ClientMessage::SignIn(SignIn::StartLogin {
            commitment: "q5Hh0Ah3m0y7yQ2l4nJx1H8h6m3vRbW1gS3c9y5nF0k".into(),
        }),
        ClientMessage::SignIn(SignIn::RevealLogin {
            nonce: "8mPz2QkWc7JrX4tB1nV6yA".into(),
        }),
        ClientMessage::Subscribe(Cursor {
            session_id: session_id(),
            after_seq: 0,
        }),
        ClientMessage::Unsubscribe {
            session_id: session_id(),
        },
        command(CommandBody::CreateSession {
            repo: Some("/home/dev/herder".into()),
            project_id: None,
            branch: Some("p0-2-protocol".into()),
            account_id: Some(AccountId::new("01J9ACCOUNT")),
            provider: Some(Provider::Claude),
            model: Some("opus".into()),
            permission_mode: Some(PermissionMode::Ask),
            failover_pin: Some(true),
            chat: false,
        }),
        command(CommandBody::CreateSession {
            repo: None,
            project_id: Some(ProjectId::new("github.com/herder-sh/herder")),
            branch: None,
            account_id: None,
            provider: None,
            model: None,
            permission_mode: None,
            failover_pin: None,
            chat: false,
        }),
        command(CommandBody::CreateSession {
            repo: None,
            project_id: None,
            branch: None,
            account_id: None,
            provider: None,
            model: None,
            permission_mode: None,
            failover_pin: None,
            chat: true,
        }),
        ClientMessage::Sync {
            token: "01J9SYNC".into(),
        },
        command(CommandBody::SendPrompt {
            session_id: session_id(),
            text: "Fix the build".into(),
            images: Vec::new(),
            files: Vec::new(),
        }),
        command(CommandBody::SendPrompt {
            session_id: session_id(),
            text: "Match this mockup".into(),
            images: vec![Image {
                media_type: "image/png".into(),
                data: Bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
            }],
            files: Vec::new(),
        }),
        command(CommandBody::SendPrompt {
            session_id: session_id(),
            text: "Sum these up".into(),
            images: Vec::new(),
            files: vec![PromptFile {
                name: "report.xlsx".into(),
                data: Bytes(b"PK\x03\x04".to_vec()),
            }],
        }),
        command(CommandBody::GetAttachment {
            session_id: session_id(),
            attachment_id: AttachmentId::new("01J9ATTACHMENT"),
            preview: false,
        }),
        command(CommandBody::GetAttachment {
            session_id: session_id(),
            attachment_id: AttachmentId::new("01J9ATTACHMENT"),
            preview: true,
        }),
        command(CommandBody::GetLatestEvents {
            session_id: session_id(),
        }),
        command(CommandBody::ShowSessions {
            session_ids: vec![session_id()],
        }),
        command(CommandBody::UnarchiveSession {
            session_id: session_id(),
        }),
        command(CommandBody::PromoteSession {
            session_id: SessionId::new("01J9HELPER"),
        }),
        command(CommandBody::ListDirectory {
            path: "~/Projects".into(),
        }),
        command(CommandBody::ForkSession {
            session_id: session_id(),
            account_id: Some(AccountId::new("01J9ACCOUNT")),
            relay: None,
        }),
        command(CommandBody::ForkSession {
            session_id: session_id(),
            account_id: None,
            relay: Some(Relay {
                host_id: HostId::new("trash-can-01"),
                project_id: ProjectId::new("github.com/herder-sh/herder"),
            }),
        }),
        command(CommandBody::UploadHistory {
            session_id: session_id(),
            part: HistoryPart::Events {
                // Every event the daemon sends: a relayed history may hold any of them.
                events: server_fixtures()
                    .into_iter()
                    .filter_map(|message| match message {
                        ServerMessage::Event(event) => Some(event),
                        _ => None,
                    })
                    .collect(),
            },
        }),
        command(CommandBody::UploadHistory {
            session_id: session_id(),
            part: HistoryPart::Image {
                attachment_id: AttachmentId::new("01J9ATTACHMENT"),
                image: Image {
                    media_type: "image/png".into(),
                    data: Bytes(b"\x89PNG".to_vec()),
                },
            },
        }),
        command(CommandBody::UploadHistory {
            session_id: session_id(),
            part: HistoryPart::File {
                attachment: Attachment {
                    attachment_id: AttachmentId::new("01J9FILE"),
                    media_type: FILE_MEDIA_TYPE.into(),
                    size: 4,
                    name: Some("data.csv".into()),
                },
                data: Bytes(b"a,b\n".to_vec()),
            },
        }),
        command(CommandBody::AddProject {
            path: "/home/dev/herder".into(),
        }),
        command(CommandBody::CloneProject {
            url: "herder-sh/herder".into(),
            path: Some("~/src/herder".into()),
        }),
        command(CommandBody::CloneProject {
            url: "git@github.com:herder-sh/herder.git".into(),
            path: None,
        }),
        command(CommandBody::InstallDeveloperTools),
        command(CommandBody::SetProjectSettings {
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            name: Some("herder".into()),
            default_permission_mode: Some(PermissionMode::AutoEdit),
            default_account: Some(AccountId::new("01J9ACCOUNT")),
            setup_command: Some("cargo fetch".into()),
            icon_background: Some("#ffffff".into()),
            private_artifacts: true,
        }),
        command(CommandBody::SetProjectSettings {
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            name: None,
            default_permission_mode: None,
            default_account: None,
            setup_command: None,
            icon_background: None,
            private_artifacts: false,
        }),
        command(CommandBody::RemoveProject {
            project_id: ProjectId::new("github.com/herder-sh/herder"),
        }),
        command(CommandBody::SetProjectIcon {
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            icon: Some(Image {
                media_type: "image/png".into(),
                data: Bytes(b"\x89PNG".to_vec()),
            }),
        }),
        command(CommandBody::SetProjectIcon {
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            icon: None,
        }),
        command(CommandBody::GetProjectIcon {
            project_id: ProjectId::new("github.com/herder-sh/herder"),
        }),
        command(CommandBody::GetHubLink),
        command(CommandBody::LinkHub {
            addresses: vec!["hub.lan:7447".into(), "10.0.0.9:7447".into()],
            fingerprint: "3f9a".repeat(16),
            pairing_code: "ABCDE-FGHJK".into(),
            backup: true,
            secrets: false,
        }),
        command(CommandBody::SetHubLink {
            backup: false,
            secrets: true,
        }),
        command(CommandBody::UnlinkHub),
        command(CommandBody::InstallHub),
        command(CommandBody::RevokeDevice {
            device_id: DeviceId::new("01J9DEVICE"),
            assertion: None,
        }),
        command(CommandBody::RevokeDevice {
            device_id: DeviceId::new("01J9DEVICE"),
            assertion: Some(Box::new(assertion())),
        }),
        command(CommandBody::PasskeyChallenge),
        command(CommandBody::ListPeople),
        command(CommandBody::Invite {
            role: Role::Member,
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::SetPersonRole {
            person_id: person_id(),
            role: Role::Owner,
            person: None,
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::SetPersonRole {
            person_id: person_id(),
            role: Role::Member,
            person: Some(PersonCard {
                name: "Sam".into(),
                passkeys: vec![passkey_key()],
            }),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::RevokePerson {
            person_id: person_id(),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::AddPasskey {
            passkey: Box::new(PersonPasskey::Register {
                registration: PasskeyRegistration {
                    id: "bmV3".into(),
                    raw_id: "bmV3".into(),
                    response: RegistrationResponse {
                        client_data_json: "e30".into(),
                        attestation_object: "o2NmbXQ".into(),
                    },
                    kind: "public-key".into(),
                },
            }),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::AddPasskey {
            passkey: Box::new(PersonPasskey::Existing {
                person_id: person_id(),
                key: passkey_key(),
                assertion: assertion(),
            }),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::RemovePasskey {
            credential_id: "Y3JlZA".into(),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::ClaimUsers {
            person: Box::new(NewPerson {
                name: "Tomas".into(),
                passkey: PersonPasskey::Existing {
                    person_id: person_id(),
                    key: passkey_key(),
                    assertion: assertion(),
                },
            }),
            also: vec![UserId::new("01J9USER")],
        }),
        command(CommandBody::DecideLeftover {
            user_id: UserId::new("01J9USER"),
            decision: LeftoverDecision::ItsMe,
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::DecideLeftover {
            user_id: UserId::new("01J9USES"),
            decision: LeftoverDecision::Remove,
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::MergePerson {
            from: person_id(),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::ApproveAction {
            request_id: "01J9REQUEST".into(),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::RefuseAction {
            request_id: "01J9REQUEST".into(),
        }),
        command(CommandBody::ApproveLogin {
            code: "K7Q-4PD".into(),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::TrustDevice {
            device: DeviceCard {
                fingerprint: "ab".repeat(32),
                client: "herder-macos/0.30.0 (Tomas’s MacBook Air)".into(),
            },
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::InspectBrowserLogin {
            code: "M5H-8DF".into(),
        }),
        command(CommandBody::ApproveBrowserLogin {
            code: "M5H-8DF".into(),
            hostname: "hub.example.test".into(),
            expires_at: "2026-10-03T12:10:00Z".parse().unwrap(),
            assertion: Box::new(assertion()),
        }),
        command(CommandBody::ListBrowserSessions),
        command(CommandBody::RevokeBrowserSession {
            session_id: BrowserSessionId::new("01J9BROWSER"),
        }),
        command(CommandBody::PairHubHost {
            host_name: "devbox".into(),
        }),
        command(CommandBody::RevokeHubHost {
            host_id: HostId::new("01J9HOST"),
        }),
        command(CommandBody::CreateSecretSet {
            set: "prod".into(),
            assertion: None,
        }),
        command(CommandBody::DeleteSecretSet {
            set: "prod".into(),
            assertion: None,
        }),
        command(CommandBody::PutSecret {
            set: "prod".into(),
            name: "STRIPE_KEY".into(),
            description: "Stripe API key for the prod account".into(),
            value: SecretValue::new("sk_test_123").unwrap(),
            assertion: None,
        }),
        command(CommandBody::DeleteSecret {
            set: "prod".into(),
            name: "STRIPE_KEY".into(),
            assertion: None,
        }),
        command(CommandBody::GetSecretToStore {
            session_id: SessionId::new("01J9SESSION"),
            approval_id: ApprovalId::new("secret-01J9"),
        }),
        command(CommandBody::ConfirmSecretStored {
            session_id: SessionId::new("01J9SESSION"),
            approval_id: ApprovalId::new("secret-01J9"),
            set: "personal".into(),
            assertion: None,
        }),
        command(CommandBody::GrantSecretSet {
            set: "prod".into(),
            host_id: HostId::new("01J9HOST"),
            host_use: false,
            assertion: None,
        }),
        command(CommandBody::RevokeSecretSet {
            set: "prod".into(),
            host_id: HostId::new("01J9HOST"),
            host_use: false,
            assertion: None,
        }),
        command(CommandBody::GrantSecretSet {
            set: "bots".into(),
            host_id: HostId::new("01J9HOST"),
            host_use: true,
            assertion: None,
        }),
        command(CommandBody::ListSecrets),
        command(CommandBody::ListBots),
        command(CommandBody::PutBot {
            bot: Box::new(slack_bot()),
        }),
        command(CommandBody::PutBot {
            bot: Box::new(telegram_bot()),
        }),
        command(CommandBody::RemoveBot {
            bot_id: BotId::new("trash-can"),
        }),
        command(CommandBody::GetBotStatus),
        command(CommandBody::GetBotMemory {
            bot_id: BotId::new("trash-can"),
        }),
        command(CommandBody::SetBotFact {
            bot_id: BotId::new("trash-can"),
            fact_id: None,
            text: "Staging deploys go through make deploy-staging".into(),
        }),
        command(CommandBody::SetBotFact {
            bot_id: BotId::new("trash-can"),
            fact_id: Some(FactId::new("01J9FACT")),
            text: "Ada leads the payments team".into(),
        }),
        command(CommandBody::DeleteBotFact {
            bot_id: BotId::new("trash-can"),
            fact_id: FactId::new("01J9FACT"),
        }),
        command(CommandBody::ClearBotMemory {
            bot_id: BotId::new("trash-can"),
        }),
        command(CommandBody::ListSecretAudit { before: None }),
        command(CommandBody::ListProviderLogins),
        command(CommandBody::StartProviderLogin {
            provider: Provider::Claude,
            name: None,
        }),
        command(CommandBody::StartProviderLogin {
            provider: Provider::Claude,
            name: Some("claude-ada@example.com.json".into()),
        }),
        command(CommandBody::CompleteProviderLogin {
            login_id: "2c3aa71dfa309d66262b1a34202481ea".into(),
            redirect_url:
                "http://localhost:54545/callback?code=abc&state=2c3aa71dfa309d66262b1a34202481ea"
                    .into(),
        }),
        command(CommandBody::CancelProviderLogin {
            login_id: "2c3aa71dfa309d66262b1a34202481ea".into(),
        }),
        command(CommandBody::SetProviderLogin {
            name: "claude-ada@example.com.json".into(),
            label: Some("Work".into()),
            fallback: Some(true),
        }),
        command(CommandBody::RemoveProviderLogin {
            name: "claude-ada@example.com.json".into(),
        }),
        command(CommandBody::ListSecretAudit { before: Some(41) }),
        command(CommandBody::ArchiveSession {
            session_id: session_id(),
        }),
        command(CommandBody::ArchiveSession {
            session_id: session_id(),
        }),
        command(CommandBody::Interrupt {
            session_id: session_id(),
        }),
        command(CommandBody::RemoveQueued {
            session_id: session_id(),
            prompt_id: PromptId::new("01J9PROMPT"),
        }),
        command(CommandBody::MoveQueued {
            session_id: session_id(),
            prompt_id: PromptId::new("01J9PROMPT"),
            before: Some(PromptId::new("01J9OTHER")),
        }),
        command(CommandBody::MoveQueued {
            session_id: session_id(),
            prompt_id: PromptId::new("01J9PROMPT"),
            before: None,
        }),
        command(CommandBody::SendQueuedNow {
            session_id: session_id(),
            prompt_id: PromptId::new("01J9PROMPT"),
        }),
        command(CommandBody::MergeQueued {
            session_id: session_id(),
            prompt_ids: vec![PromptId::new("01J9PROMPT"), PromptId::new("01J9OTHER")],
        }),
        command(CommandBody::SetModel {
            session_id: session_id(),
            model: "sonnet".into(),
        }),
        command(CommandBody::SwitchAccount {
            session_id: session_id(),
            account_id: AccountId::new("01J9ACCOUNT2"),
        }),
        command(CommandBody::SwitchProvider {
            session_id: session_id(),
            account_id: AccountId::new("01J9ACCOUNT3"),
            model: Some("gpt-5-codex".into()),
        }),
        command(CommandBody::LinkPr {
            session_id: session_id(),
            number: 42,
        }),
        command(CommandBody::UnlinkPr {
            session_id: session_id(),
            number: 42,
        }),
        command(CommandBody::RenameSession {
            session_id: session_id(),
            title: "Flaky auth tests".into(),
        }),
        command(CommandBody::RetitleSession {
            session_id: session_id(),
        }),
        command(CommandBody::ComposeDown {
            session_id: session_id(),
            project: "app".into(),
        }),
        command(CommandBody::OpenTerminal {
            session_id: session_id(),
            cols: 120,
            rows: 40,
            assertion: None,
        }),
        command(CommandBody::OpenTerminal {
            session_id: session_id(),
            cols: 120,
            rows: 40,
            assertion: Some(Box::new(assertion())),
        }),
        command(CommandBody::AddAccount {
            account_id: AccountId::new("claude-work"),
            provider: Provider::Claude,
            label: Some("Work".into()),
            config_dir: Some("~/.claude-work".into()),
            cols: 120,
            rows: 40,
        }),
        command(CommandBody::AddEndpointAccount {
            account_id: AccountId::new("claude-fleet"),
            provider: Provider::Claude,
            label: Some("Fleet".into()),
            endpoint: "http://127.0.0.1:8317".into(),
            key: Some(SecretValue::new("cpa_client_key").unwrap()),
            key_secret: None,
        }),
        command(CommandBody::AddEndpointAccount {
            account_id: AccountId::new("claude-hub"),
            provider: Provider::Claude,
            label: None,
            endpoint: "https://hub.example.com:8317".into(),
            key: None,
            key_secret: Some("CLIPROXYAPI_KEY".parse().unwrap()),
        }),
        command(CommandBody::RemoveAccount {
            account_id: AccountId::new("claude-work"),
        }),
        command(CommandBody::UseHubAccounts),
        command(CommandBody::InstallProvider {
            provider: Provider::Cursor,
            cols: 120,
            rows: 40,
        }),
        command(CommandBody::LogInAccount {
            account_id: AccountId::new("claude-work"),
            cols: 120,
            rows: 40,
        }),
        command(CommandBody::SetAccountSettings {
            account_id: AccountId::new("01J9ACCOUNT"),
            label: "Personal".into(),
            config_dir: Some("~/.claude-personal".into()),
            fallback: Some(true),
            endpoint: None,
            key: None,
            key_secret: None,
        }),
        command(CommandBody::SetAccountSettings {
            account_id: AccountId::new("claude-fleet"),
            label: "Fleet".into(),
            config_dir: None,
            fallback: None,
            endpoint: Some("https://hub.example.com:8317".into()),
            key: Some(SecretValue::new("cpa_rotated_key").unwrap()),
            key_secret: None,
        }),
        command(CommandBody::SetAccountSettings {
            account_id: AccountId::new("claude-hub"),
            label: "Hub".into(),
            config_dir: None,
            fallback: None,
            endpoint: None,
            key: None,
            key_secret: Some("cliproxyapi-host/CLIPROXYAPI_KEY".parse().unwrap()),
        }),
        command(CommandBody::SetResourceLimits { max_turns: 6 }),
        command(CommandBody::GetSettings),
        command(CommandBody::GetHubWork),
        command(CommandBody::SetHubWork {
            settings: HubWorkSettings {
                max_permission: PermissionMode::AutoEdit,
            },
        }),
        command(CommandBody::GetUsageSummary {
            period: UsagePeriod::Day,
        }),
        command(CommandBody::GetUsageSummary {
            period: UsagePeriod::Week,
        }),
        command(CommandBody::GetUsageSummary {
            period: UsagePeriod::ThirtyDays,
        }),
        command(CommandBody::GetUsageSummary {
            period: UsagePeriod::Month,
        }),
        command(CommandBody::GetHubUsage {
            period: UsagePeriod::Week,
        }),
        command(CommandBody::SetSettings {
            settings: Box::new(settings()),
        }),
        command(CommandBody::SetSettings {
            settings: Box::new(DaemonSettings {
                log: LogSettings {
                    level: "warn".into(),
                    format: LogFormat::Json,
                },
                ..settings()
            }),
        }),
        command(CommandBody::RestartDaemon),
        command(CommandBody::UpdateDaemon {
            when: UpdateWhen::Idle,
        }),
        command(CommandBody::UpdateDaemon {
            when: UpdateWhen::Now,
        }),
        command(CommandBody::SetSkillsRepo {
            url: "git@github.com:you/herder-skills.git".into(),
        }),
        command(CommandBody::PutSkill {
            name: "release-notes".into(),
            files: vec![
                SkillFile {
                    path: "SKILL.md".into(),
                    data: Bytes(b"---\nname: release-notes\n---\n".to_vec()),
                    executable: false,
                },
                SkillFile {
                    path: "scripts/collect.sh".into(),
                    data: Bytes(b"#!/bin/sh\n".to_vec()),
                    executable: true,
                },
            ],
        }),
        command(CommandBody::DeleteSkill {
            name: "release-notes".into(),
        }),
        command(CommandBody::ImportSkill {
            git_url: "https://github.com/anthropics/skills".into(),
            path: Some("skills/pdf".into()),
        }),
        command(CommandBody::ImportSkill {
            git_url: "https://github.com/you/one-skill".into(),
            path: None,
        }),
        command(CommandBody::PullSkills),
        command(CommandBody::SetSkillEnabled {
            name: "release-notes".into(),
            enabled: false,
        }),
        command(CommandBody::AttachTerminal {
            terminal_id: terminal_id(),
            assertion: None,
        }),
        command(CommandBody::DetachTerminal {
            terminal_id: terminal_id(),
        }),
        command(CommandBody::CloseTerminal {
            terminal_id: terminal_id(),
        }),
        command(CommandBody::ResizeTerminal {
            terminal_id: terminal_id(),
            cols: 80,
            rows: 24,
        }),
        command(CommandBody::TerminalInput {
            terminal_id: terminal_id(),
            data: Bytes(b"ls\r\x1b[A\xff".to_vec()),
        }),
        command(CommandBody::GetRemoteAccess),
        command(CommandBody::SetRemoteAccess {
            settings: Box::new(remote_access_settings()),
        }),
        command(CommandBody::SetRemoteAccess {
            settings: Box::default(),
        }),
        command(CommandBody::EnrollWireGuard {
            public_key: "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=".into(),
        }),
        command(CommandBody::UnenrollWireGuard),
        command(CommandBody::GetWebArtifacts),
        command(CommandBody::SetWebArtifacts {
            settings: Box::new(web_artifact_settings()),
        }),
        command(CommandBody::SetWebArtifacts {
            settings: Box::default(),
        }),
        command(CommandBody::CheckWebArtifacts {
            settings: Box::new(web_artifact_settings()),
        }),
        command(CommandBody::ListPublishedArtifacts),
        command(CommandBody::UnpublishArtifact {
            artifact_id: ArtifactId::new("01J9ARTIFACT"),
        }),
        command(CommandBody::GetRelayToken),
        command(CommandBody::GetSignInPass),
        command(CommandBody::RegisterPush {
            registration: herder_protocol::PushRegistration {
                token: "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90".into(),
                environment: herder_protocol::PushEnvironment::Production,
                topic: "sh.herder.Herder".into(),
            },
        }),
        command(CommandBody::RegisterPush {
            registration: herder_protocol::PushRegistration {
                token: "0f1e2d3c".into(),
                environment: herder_protocol::PushEnvironment::Sandbox,
                topic: "sh.herder.Herder".into(),
            },
        }),
        command(CommandBody::UnregisterPush),
    ];
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
        PermissionMode::FullAccess,
    ] {
        messages.push(command(CommandBody::SetPermissionMode {
            session_id: session_id(),
            mode,
        }));
    }
    for answer in [
        Answer::Text {
            text: "Use the staging database".into(),
        },
        Answer::Choice { index: 1 },
        Answer::Choices {
            indices: vec![0, 2],
        },
    ] {
        messages.push(command(CommandBody::AnswerQuestion {
            session_id: session_id(),
            question_id: QuestionId::new("01J9QUESTION"),
            answer,
            images: Vec::new(),
            files: Vec::new(),
        }));
    }
    messages.push(command(CommandBody::AnswerQuestion {
        session_id: session_id(),
        question_id: QuestionId::new("01J9QUESTION"),
        answer: Answer::Text {
            text: "Like this photo".into(),
        },
        images: vec![Image {
            media_type: "image/png".into(),
            data: Bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
        }],
        files: vec![PromptFile {
            name: "notes.txt".into(),
            data: Bytes(b"notes".to_vec()),
        }],
    }));
    for decision in [ApprovalDecision::Allow, ApprovalDecision::Deny] {
        messages.push(command(CommandBody::AnswerApproval {
            session_id: session_id(),
            approval_id: ApprovalId::new("01J9APPROVAL"),
            decision,
        }));
    }
    messages.extend(schedules::commands().into_iter().map(command));
    messages.extend(personal_agent::commands().into_iter().map(command));
    messages.extend(placement::commands().into_iter().map(command));
    messages
}

/// One message per variant of every daemon-sent type, and every value of its enums.
fn server_fixtures() -> Vec<ServerMessage> {
    let session_id = || SessionId::new("01J9SESSION");
    let account_id = || AccountId::new("01J9ACCOUNT");
    let turn_id = || TurnId::new("01J9TURN");
    let terminal_id = || TerminalId::new("01J9TERMINAL");
    let owner = Some("01J9OWNER");
    let mut messages = vec![
        ServerMessage::Hello(ServerHello {
            protocol_version: PROTOCOL_VERSION,
            host_id: HostId::new("01J9HOST"),
            host_name: "build-box".into(),
            user_id: UserId::new("01J9OWNER"),
            device_id: DeviceId::new("01J9DEVICE"),
            role: Role::Owner,
            person_id: Some(person_id()),
            herder_version: Some("0.14.0".into()),
            addresses: vec!["10.0.4.17:7447".into(), "[fd00::17]:7447".into()],
            deflate: true,
        }),
        ServerMessage::SignInChallenge {
            challenge: PasskeyChallenge {
                rp_id: PASSKEY_RP_ID.into(),
                challenge: "Y2hhbGxlbmdl".into(),
                expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                allow_credentials: Vec::new(),
            },
            registration: Some(PasskeyCreation {
                rp_id: PASSKEY_RP_ID.into(),
                challenge: "Y2hhbGxlbmdm".into(),
                person_id: person_id(),
                user_handle: "AZOq8nYbd1CnA0p0V0f1Rw".into(),
                expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
            }),
            hosts: Vec::new(),
        },
        ServerMessage::SignInChallenge {
            challenge: PasskeyChallenge {
                rp_id: PASSKEY_RP_ID.into(),
                challenge: "Y2hhbGxlbmdl".into(),
                expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                allow_credentials: vec!["Y3JlZC0x".into(), "Y3JlZC0y".into()],
            },
            registration: None,
            hosts: vec![HostChallenge {
                host_id: HostId::new("01J9HOST"),
                fingerprint: "ab".repeat(32),
                challenge: PasskeyChallenge {
                    rp_id: PASSKEY_RP_ID.into(),
                    challenge: "aG9zdA".into(),
                    expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                    allow_credentials: Vec::new(),
                },
            }],
        },
        ServerMessage::ApprovalRequest(ApprovalRequest {
            request_id: "01J9REQUEST".into(),
            action: "Open a terminal".into(),
            client: "herder-tui/0.17.0".into(),
            expires_at: "2026-10-03T12:02:00Z".parse().unwrap(),
        }),
        ServerMessage::ApprovalClosed {
            request_id: "01J9REQUEST".into(),
        },
        ServerMessage::LoginSeed {
            seed: "Xc3v9TzQm2LkP8wB5nR1yA".into(),
        },
        ServerMessage::LoginRequest {
            expires_at: "2026-10-03T12:10:00Z".parse().unwrap(),
        },
        ServerMessage::Sessions {
            sessions: vec![
                SessionHead {
                    session_id: session_id(),
                    host_id: None,
                    head_seq: 12,
                    status: SessionStatus::Running,
                    parent: None,
                    parent_host: None,
                    task: None,
                    title: Some("Flaky auth tests".into()),
                    summary: Some("Fixes the flaky auth tests; the fix is in review.".into()),
                    project_id: Some(ProjectId::new("github.com/herder-sh/herder")),
                    account_id: account_id(),
                    children_need_you: 1,
                    queue: vec![
                        QueuedPrompt {
                            prompt_id: PromptId::new("01J9PROMPT"),
                            text: "Then update the docs".into(),
                            images: 1,
                            files: 2,
                            by: Some(UserId::new("01J9OWNER")),
                            agent_message: None,
                        },
                        QueuedPrompt {
                            prompt_id: PromptId::new("01J9OTHER"),
                            text: "Review my change".into(),
                            images: 0,
                            files: 0,
                            by: None,
                            agent_message: Some(AgentMessage {
                                sender_session_id: SessionId::new("01J9SENDER"),
                                message_id: "review-1".into(),
                                hop_count: 1,
                                permission_ceiling: PermissionMode::Ask,
                            }),
                        },
                    ],
                    threads: vec![thread()],
                    chat: false,
                    origin: Some(SessionOrigin {
                        bot_id: BotId::new("trash-can"),
                        kind: BotKind::Slack,
                        by: "Ada".into(),
                        place: BotPlace::Channel {
                            name: "general".into(),
                        },
                    }),
                    personal_agent: None,
                    schedule_run: None,
                },
                SessionHead {
                    session_id: SessionId::new("01J9CHILD"),
                    host_id: Some(HostId::new("01J9HOST")),
                    head_seq: 4,
                    status: SessionStatus::NeedsYou,
                    parent: Some(session_id()),
                    parent_host: None,
                    task: Some("Fix the flaky auth tests".into()),
                    title: None,
                    summary: None,
                    project_id: None,
                    account_id: account_id(),
                    children_need_you: 0,
                    queue: Vec::new(),
                    threads: Vec::new(),
                    chat: false,
                    origin: None,
                    personal_agent: None,
                    schedule_run: None,
                },
                SessionHead {
                    session_id: SessionId::new("01J9CHAT"),
                    host_id: None,
                    head_seq: 2,
                    status: SessionStatus::Idle,
                    parent: None,
                    parent_host: None,
                    task: None,
                    title: Some("What is a monad?".into()),
                    summary: None,
                    project_id: None,
                    account_id: account_id(),
                    children_need_you: 0,
                    queue: Vec::new(),
                    threads: Vec::new(),
                    chat: true,
                    origin: Some(SessionOrigin {
                        bot_id: BotId::new("trash-can"),
                        kind: BotKind::Telegram,
                        by: "Ada".into(),
                        place: BotPlace::Direct,
                    }),
                    personal_agent: None,
                    schedule_run: None,
                },
                SessionHead {
                    session_id: SessionId::new("01J9AGENT"),
                    host_id: None,
                    head_seq: 3,
                    status: SessionStatus::Idle,
                    parent: None,
                    parent_host: None,
                    task: None,
                    title: Some("Collie".into()),
                    summary: None,
                    project_id: None,
                    account_id: account_id(),
                    children_need_you: 0,
                    queue: Vec::new(),
                    threads: Vec::new(),
                    chat: true,
                    origin: None,
                    personal_agent: Some(PersonId::new("01J9OWNER")),
                    schedule_run: None,
                },
            ],
        },
        ServerMessage::Synced {
            token: "01J9SYNC".into(),
        },
        ServerMessage::DaemonUpdate {
            stage: UpdateStage::WaitingForIdle { running_turns: 2 },
        },
        ServerMessage::DaemonUpdate {
            stage: UpdateStage::Downloading {
                from: "0.13.0".into(),
                to: "0.14.0".into(),
            },
        },
        ServerMessage::DaemonUpdate {
            stage: UpdateStage::Restarting {
                from: "0.13.0".into(),
                to: "0.14.0".into(),
            },
        },
        ServerMessage::DaemonUpdate {
            stage: UpdateStage::UpToDate {
                version: "0.14.0".into(),
            },
        },
        ServerMessage::DaemonUpdate {
            stage: UpdateStage::Failed {
                reason: "checksum mismatch".into(),
            },
        },
        ServerMessage::Snapshot {
            session_id: session_id(),
            item: item(ItemBody::AssistantMessage {
                text: "Looking at".into(),
            }),
        },
        ServerMessage::Delta {
            session_id: session_id(),
            item_id: ItemId::new("01J9ITEM"),
            text: " the build".into(),
        },
        ServerMessage::TerminalOutput {
            terminal_id: terminal_id(),
            data: Bytes(b"\x1b[32mok\x1b[0m\r\n\xc3".to_vec()),
        },
        ServerMessage::TerminalClosed {
            terminal_id: terminal_id(),
            exit_code: Some(1),
        },
        ServerMessage::TerminalClosed {
            terminal_id: terminal_id(),
            exit_code: None,
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Applied,
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::SessionCreated {
                session_id: session_id(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::TerminalOpened {
                terminal_id: terminal_id(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Attachment {
                media_type: "image/png".into(),
                data: Bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::LatestEvents {
                events: vec![Event {
                    session_id: SessionId::new("01J9SESSION"),
                    seq: 4210,
                    at: at(),
                    by: None,
                    body: EventBody::TurnCompleted {
                        turn_id: TurnId::new("01J9TURN"),
                        usage: None,
                    },
                }],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::HubLink {
                is_hub: false,
                hub: Some(LinkedHub {
                    address: "hub.lan:7447".into(),
                    fingerprint: "3f9a".repeat(16),
                    backup: true,
                    secrets: false,
                    cliproxyapi: Some("https://cpa.lan:8317".into()),
                }),
                volume: None,
                local_hub: false,
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::HubLink {
                is_hub: true,
                hub: None,
                volume: Some(HubVolume {
                    total_bytes: 500_000_000_000,
                    used_bytes: 420_000_000_000,
                }),
                local_hub: false,
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::HubWork {
                settings: HubWorkSettings {
                    max_permission: PermissionMode::FullAccess,
                },
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Settings {
                settings: Box::new(settings()),
                restart_required: true,
                data_dir: "/home/u/.local/share/herder".into(),
                is_hub: false,
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Settings {
                settings: Box::new(DaemonSettings {
                    log: LogSettings {
                        level: "info".into(),
                        format: LogFormat::Json,
                    },
                    binaries: Vec::new(),
                    titles: TitleSettings {
                        enabled: false,
                        provider: None,
                        model: None,
                        account: None,
                    },
                    ..settings()
                }),
                restart_required: false,
                data_dir: "/var/lib/herder".into(),
                is_hub: true,
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::UsageSummary {
                period: UsagePeriod::Month,
                since: "2026-10-01T00:00:00Z".parse().unwrap(),
                totals: vec![
                    UsageTotal {
                        account_id: AccountId::new("01J9ACCOUNT"),
                        provider: Provider::Claude,
                        model: "claude-opus-4-1".into(),
                        turns: 12,
                        input: 48_000,
                        output: 9_500,
                        cache_read: 1_200_000,
                        cache_write: 64_000,
                        cost_usd: 4.82,
                        cost_estimated: false,
                    },
                    UsageTotal {
                        account_id: AccountId::new("01J9CODEX"),
                        provider: Provider::Codex,
                        model: "gpt-5-codex".into(),
                        turns: 3,
                        input: 20_000,
                        output: 4_000,
                        cache_read: 80_000,
                        cache_write: 0,
                        cost_usd: 0.31,
                        cost_estimated: true,
                    },
                ],
                failovers: vec![FailoverTotal {
                    account_id: AccountId::new("01J9ACCOUNT"),
                    limit_hits: 2,
                    failovers_out: 2,
                    failovers_in: 1,
                }],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::UsageSummary {
                period: UsagePeriod::Day,
                since: "2026-10-03T12:00:00Z".parse().unwrap(),
                totals: Vec::new(),
                failovers: Vec::new(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::UsageSummary {
                period: UsagePeriod::Week,
                since: "2026-09-27T12:00:00Z".parse().unwrap(),
                totals: Vec::new(),
                failovers: Vec::new(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::UsageSummary {
                period: UsagePeriod::ThirtyDays,
                since: "2026-09-04T12:00:00Z".parse().unwrap(),
                totals: Vec::new(),
                failovers: Vec::new(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::HubUsage {
                period: UsagePeriod::Week,
                since: "2026-09-27T12:00:00Z".parse().unwrap(),
                totals: vec![HubUsageTotal {
                    pin: "claude-ada".into(),
                    host_id: HostId::new("01J9HOST"),
                    day: "2026-10-03".into(),
                    usage: UsageTotal {
                        account_id: AccountId::new("vault-claude-ada"),
                        provider: Provider::Claude,
                        model: "claude-opus-5-5".into(),
                        turns: 3,
                        input: 1_200,
                        output: 800,
                        cache_read: 40_000,
                        cache_write: 2_000,
                        cost_usd: 0.42,
                        cost_estimated: true,
                    },
                }],
                failovers: vec![HubFailoverTotal {
                    pin: "claude-ada".into(),
                    host_id: HostId::new("01J9HOST"),
                    failovers: FailoverTotal {
                        account_id: AccountId::new("vault-claude-ada"),
                        limit_hits: 2,
                        failovers_out: 1,
                        failovers_in: 0,
                    },
                }],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::OwnershipClaim {
                code: "K7Q-4PD".into(),
                fingerprint: "3f9a".repeat(16),
                addresses: vec!["192.168.1.20:7447".into(), "[fd00::20]:7447".into()],
                expires_at: "2026-10-03T12:10:00Z".parse().unwrap(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::PasskeyChallenge {
                challenge: PasskeyChallenge {
                    rp_id: PASSKEY_RP_ID.into(),
                    challenge: "Y2hhbGxlbmdl".into(),
                    expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                    allow_credentials: Vec::new(),
                },
                registration: None,
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::PasskeyChallenge {
                challenge: PasskeyChallenge {
                    rp_id: PASSKEY_RP_ID.into(),
                    challenge: "Y2hhbGxlbmdl".into(),
                    expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                    allow_credentials: Vec::new(),
                },
                registration: Some(PasskeyCreation {
                    rp_id: PASSKEY_RP_ID.into(),
                    challenge: "Y2hhbGxlbmdm".into(),
                    person_id: person_id(),
                    user_handle: "AZOq8nYbd1CnA0p0V0f1Rw".into(),
                    expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                }),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::People {
                people: vec![PersonInfo {
                    person_id: person_id(),
                    name: "Tomas".into(),
                    role: Role::Owner,
                    passkeys: vec![passkey_key()],
                    devices: vec![UserDevice {
                        fingerprint: String::new(),
                        device_id: DeviceId::new("01J9DEVICE"),
                        client: "herder-ios/0.7.0".into(),
                        paired_at: "2026-10-03T12:00:00Z".parse().unwrap(),
                        last_seen: None,
                        online: true,
                        host_only: false,
                    }],
                }],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Invite {
                invite: "ABCDE-FGHJK-MNPQR-STVWX".into(),
                role: Role::Member,
                fingerprint: "3f9a".repeat(16),
                addresses: vec!["192.168.1.20:7447".into()],
                expires_at: "2026-10-04T12:00:00Z".parse().unwrap(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Claimed {
                person_id: person_id(),
                hosts: vec!["trash-can-01".into()],
                leftovers: vec![UserInfo {
                    user_id: UserId::new("01J9USER"),
                    name: "owner".into(),
                    role: Role::Owner,
                    devices: Vec::new(),
                }],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::LoginApproved {
                device_id: DeviceId::new("01J9DEVICE"),
                client: "herder-tui/0.7.0".into(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::BrowserLoginRequest {
                hostname: "hub.example.test".into(),
                client: "Safari on macOS".into(),
                expires_at: "2026-10-03T12:10:00Z".parse().unwrap(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::BrowserSessions {
                sessions: vec![BrowserSession {
                    session_id: BrowserSessionId::new("01J9BROWSER"),
                    person_id: person_id(),
                    hostname: "hub.example.test".into(),
                    client: "Safari on macOS".into(),
                    created_at: "2026-10-03T12:05:00Z".parse().unwrap(),
                    expires_at: "2026-11-02T12:05:00Z".parse().unwrap(),
                }],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::SecretToStore {
                value: SecretValue::new("-----BEGIN PRIVATE KEY-----\nMIGT\n").unwrap(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::HostPairing {
                code: "ABCDE-FGHJK".into(),
                expires_at: "2026-10-03T12:10:00Z".parse().unwrap(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Secrets {
                sets: vec![
                    SecretSet {
                        name: "bots".into(),
                        hosts: Vec::new(),
                        host_use: vec![HostId::new("01J9HOST")],
                    },
                    SecretSet {
                        name: "prod".into(),
                        hosts: vec![HostId::new("01J9HOST")],
                        host_use: Vec::new(),
                    },
                ],
                secrets: vec![secret_info()],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Bots {
                bots: vec![slack_bot(), telegram_bot()],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::BotMemory {
                bot_id: BotId::new("trash-can"),
                memory: BotMemory {
                    facts: vec![
                        BotFact {
                            id: FactId::new("01J9FACT"),
                            text: "Staging deploys go through make deploy-staging".into(),
                            learned_at: "2026-10-27T09:00:00Z".parse().unwrap(),
                            thread: Some(thread()),
                            place: Some(BotPlace::Channel {
                                name: "general".into(),
                            }),
                            by: Some("Ada".into()),
                        },
                        BotFact {
                            id: FactId::new("01J9FACT2"),
                            text: "Ada leads the payments team".into(),
                            learned_at: "2026-10-27T10:00:00Z".parse().unwrap(),
                            thread: None,
                            place: None,
                            by: None,
                        },
                    ],
                },
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::BotStatus {
                bots: [
                    BotState::Connecting,
                    BotState::Connected,
                    BotState::WaitingForHub,
                    BotState::TokenRejected,
                    BotState::Unsupported,
                ]
                .into_iter()
                .map(|state| BotStatus {
                    bot_id: BotId::new("trash-can"),
                    state,
                    last_error: (state == BotState::TokenRejected).then(|| BotError {
                        at: at(),
                        message: "invalid_auth".into(),
                    }),
                })
                .collect(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::ProviderLogins {
                logins: vec![
                    ProviderLogin {
                        name: "claude-ada@example.com.json".into(),
                        provider: Provider::Claude,
                        label: Some("ada@example.com".into()),
                        email: Some("ada@example.com".into()),
                        fallback: false,
                        usage: vec![UsageWindow {
                            window: "five_hour".into(),
                            used_percent: 42.0,
                            resets_at: Some(at()),
                        }],
                        pin: "claude-ada-example-com".into(),
                        state: ProviderLoginState::Active,
                        until: None,
                        message: None,
                    },
                    ProviderLogin {
                        name: "codex-ada@example.com-plus.json".into(),
                        provider: Provider::Codex,
                        label: Some("ada@example.com".into()),
                        email: None,
                        fallback: true,
                        usage: Vec::new(),
                        pin: "codex-ada-example-com-plus".into(),
                        state: ProviderLoginState::CoolingDown,
                        until: Some(at()),
                        message: Some("quota exhausted".into()),
                    },
                    ProviderLogin {
                        name: "claude-old.json".into(),
                        provider: Provider::Claude,
                        label: None,
                        email: None,
                        fallback: false,
                        usage: Vec::new(),
                        pin: "claude-old".into(),
                        state: ProviderLoginState::NeedsSignIn,
                        until: None,
                        message: Some("unauthorized (refresh token invalid)".into()),
                    },
                    ProviderLogin {
                        name: "codex-broken.json".into(),
                        provider: Provider::Codex,
                        label: None,
                        email: None,
                        fallback: false,
                        usage: Vec::new(),
                        pin: "codex-broken".into(),
                        state: ProviderLoginState::Error,
                        until: None,
                        message: None,
                    },
                    ProviderLogin {
                        name: "codex-off.json".into(),
                        provider: Provider::Codex,
                        label: None,
                        email: None,
                        fallback: false,
                        usage: Vec::new(),
                        pin: "codex-off".into(),
                        state: ProviderLoginState::Disabled,
                        until: None,
                        message: None,
                    },
                ],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::ProviderLoginStarted {
                login_id: "2c3aa71dfa309d66262b1a34202481ea".into(),
                url: "https://claude.ai/oauth/authorize?state=2c3aa71dfa309d66262b1a34202481ea"
                    .into(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::RemoteAccess {
                remote_access: Box::new(RemoteAccess {
                    settings: Some(remote_access_settings()),
                    wireguard: Some(WireGuardOffer {
                        endpoint: "home.example.net:51900".into(),
                        enrolled: true,
                    }),
                    relay: Some(RouteStatus {
                        url: "https://herder-relay.example.workers.dev".into(),
                        state: RouteState::Up,
                        error: None,
                    }),
                    tunnel: Some(RouteStatus {
                        url: String::new(),
                        state: RouteState::Failed,
                        error: Some("the API token may not edit DNS in example.com".into()),
                    }),
                }),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::RemoteAccess {
                remote_access: Box::new(RemoteAccess {
                    tunnel: Some(RouteStatus {
                        url: "wss://hub.example.com".into(),
                        state: RouteState::SettingUp,
                        error: None,
                    }),
                    ..RemoteAccess::default()
                }),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::WireGuardEnrolled {
                enrollment: WireGuardEnrollment {
                    endpoint: "home.example.net:51900".into(),
                    hub_public_key: "HIgo9xNzJMWLKASShiTqIybxZ0U3wGLiUeJ1PKf8ykw=".into(),
                    address: "10.247.0.2".into(),
                    hub_address: "10.247.0.1:7447".into(),
                },
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::RelayToken {
                grant: relay_grant(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::SignInPass {
                pass: herder_protocol::SignInPass {
                    wireguard: Some(herder_protocol::WireGuardPass {
                        private_key: "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=".into(),
                        enrollment: WireGuardEnrollment {
                            endpoint: "home.example.net:51900".into(),
                            hub_public_key: "HIgo9xNzJMWLKASShiTqIybxZ0U3wGLiUeJ1PKf8ykw=".into(),
                            address: "10.247.255.254".into(),
                            hub_address: "10.247.0.1:7447".into(),
                        },
                    }),
                    relay: Some(relay_grant()),
                },
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::SignInPass {
                pass: herder_protocol::SignInPass::default(),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::WebArtifacts {
                web_artifacts: Box::new(WebArtifacts {
                    settings: web_artifact_settings(),
                    deployment: false,
                    storage_keys: true,
                }),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::WebArtifacts {
                web_artifacts: Box::new(WebArtifacts {
                    settings: WebArtifactSettings::default(),
                    deployment: true,
                    storage_keys: false,
                }),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::WebArtifactsCheck {
                check: WebArtifactsCheck {
                    https: WebArtifactsProbe {
                        ok: true,
                        message: "https://artifacts.example.com reaches this hub".into(),
                    },
                    storage: WebArtifactsProbe {
                        ok: false,
                        message: "the bucket refused the request: access denied".into(),
                    },
                },
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::PublishedArtifacts {
                artifacts: vec![
                    PublishedArtifact {
                        artifact_id: ArtifactId::new("01J9ARTIFACT"),
                        title: Some("Quarterly plan".into()),
                        url: "https://artifacts.example.com/a/01J9ARTIFACT".into(),
                        latest_version_id: ArtifactVersionId::new("01J9VERSION"),
                        versions: 3,
                        updated_at: at(),
                    },
                    PublishedArtifact {
                        artifact_id: ArtifactId::new("01J9ARTIFACU"),
                        title: None,
                        url: "https://artifacts.example.com/a/01J9ARTIFACU".into(),
                        latest_version_id: ArtifactVersionId::new("01J9VERSIOO"),
                        versions: 1,
                        updated_at: at(),
                    },
                ],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::SecretAudit {
                entries: vec![
                    SecretAccess {
                        id: 43,
                        at: at(),
                        host_id: HostId::new("01J9HOST"),
                        session_id: None,
                        purpose: Some("bot:trip1-team".into()),
                        set: "bots".into(),
                        name: "SLACK_BOT_TOKEN".into(),
                    },
                    SecretAccess {
                        id: 42,
                        at: at(),
                        host_id: HostId::new("01J9HOST"),
                        session_id: Some(SessionId::new("01J9SESSION")),
                        purpose: None,
                        set: "prod".into(),
                        name: "STRIPE_KEY".into(),
                    },
                ],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::ProjectIcon {
                icon: "5f1d5c3b2a7e9e0c4b1f8a6d3e2c1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a0".into(),
                media_type: "image/svg+xml".into(),
                data: Bytes(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec()),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::Directory {
                path: "/home/dev/Projects".into(),
                entries: vec![
                    DirectoryEntry {
                        name: "herder".into(),
                        is_dir: true,
                        is_repo: true,
                    },
                    DirectoryEntry {
                        name: "notes.md".into(),
                        is_dir: false,
                        is_repo: false,
                    },
                ],
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::ProjectAdded {
                project_id: ProjectId::new("github.com/herder-sh/herder"),
            },
        },
        ServerMessage::CommandAccepted {
            command_id: CommandId::new("01J9COMMAND"),
            result: CommandResult::SessionForked {
                session_id: SessionId::new("01J9SESSION2"),
                account_id: AccountId::new("01J9ACCOUNT"),
                forked_from: SessionId::new("01J9SESSION"),
                from_host_id: HostId::new("01J9HOST2"),
            },
        },
        event(
            1,
            owner,
            EventBody::SessionCreated {
                repo: "/home/dev/herder".into(),
                worktree: "/home/dev/herder-p0-2-protocol".into(),
                branch: Some("p0-2-protocol".into()),
                provider: Provider::Claude,
                account_id: account_id(),
                model: "opus".into(),
                permission_mode: PermissionMode::Ask,
                parent: None,
                parent_host: None,
                task: None,
                failover_pin: Some(false),
                chat: false,
                origin: Some(SessionOrigin {
                    bot_id: BotId::new("trash-can"),
                    kind: BotKind::Slack,
                    by: "Ada".into(),
                    place: BotPlace::Channel {
                        name: "general".into(),
                    },
                }),
                personal_agent: None,
                schedule_run: None,
            },
        ),
        event(2, owner, EventBody::TurnStarted { turn_id: turn_id() }),
        event(
            3,
            owner,
            EventBody::ItemAdded {
                item: item(ItemBody::UserMessage {
                    text: "Fix the build".into(),
                    attachments: vec![
                        Attachment {
                            attachment_id: AttachmentId::new("01J9ATTACHMENT"),
                            media_type: "image/png".into(),
                            size: 8,
                            name: None,
                        },
                        Attachment {
                            attachment_id: AttachmentId::new("01J9FILE"),
                            media_type: FILE_MEDIA_TYPE.into(),
                            size: 2048,
                            name: Some("spec.pdf".into()),
                        },
                    ],
                }),
            },
        ),
        event(
            4,
            None,
            EventBody::ItemAdded {
                item: item(ItemBody::Reasoning {
                    text: "The linker fails".into(),
                }),
            },
        ),
        event(
            5,
            None,
            EventBody::ItemAdded {
                item: item(ItemBody::ToolCall {
                    name: "Bash".into(),
                    input: json!({ "command": "cargo build", "timeout": 120 }),
                }),
            },
        ),
        event(
            6,
            None,
            EventBody::ApprovalRequested {
                approval_id: ApprovalId::new("01J9APPROVAL"),
                turn_id: turn_id(),
                tool_call_id: ItemId::new("01J9ITEM"),
                summary: "Run cargo build".into(),
                routed_to: Route::User,
                reason: None,
                secret: None,
                secret_request: None,
            },
        ),
        event(
            7,
            None,
            EventBody::ApprovalRequested {
                approval_id: ApprovalId::new("secret-01J9"),
                turn_id: turn_id(),
                tool_call_id: ItemId::new("01J9STORE"),
                summary: "Store ~/Downloads/AuthKey_X.p8 (257 B) as ASC_PRIVATE_KEY in personal"
                    .into(),
                routed_to: Route::User,
                reason: None,
                secret: Some(SecretStoreRequest {
                    path: "~/Downloads/AuthKey_X.p8".into(),
                    bytes: 257,
                    fingerprint: "2bb80d53".into(),
                    set: "personal".into(),
                    name: "ASC_PRIVATE_KEY".into(),
                    description: "App Store Connect API key".into(),
                    delete_file_after: true,
                }),
                secret_request: None,
            },
        ),
        event(
            7,
            None,
            EventBody::ApprovalRequested {
                approval_id: ApprovalId::new("secret-01J9ASK"),
                turn_id: turn_id(),
                tool_call_id: ItemId::new("01J9REQUEST"),
                summary: "Supply GITHUB_SIEM_PAT in coingate".into(),
                routed_to: Route::User,
                reason: None,
                secret: None,
                secret_request: Some(SecretRequest {
                    set: "coingate".into(),
                    name: "GITHUB_SIEM_PAT".into(),
                    description: "GitHub fine-grained PAT, read-only on the org audit log".into(),
                    replaces: true,
                }),
            },
        ),
        event(
            8,
            None,
            EventBody::ItemAdded {
                item: item(ItemBody::ToolResult {
                    call_id: ItemId::new("01J9ITEM"),
                    output: "Finished".into(),
                    is_error: false,
                }),
            },
        ),
        event(
            9,
            None,
            EventBody::ItemAdded {
                item: item(ItemBody::AssistantMessage {
                    text: "Fixed.".into(),
                }),
            },
        ),
        event(
            10,
            None,
            EventBody::TurnCompleted {
                turn_id: turn_id(),
                usage: Some(TurnUsage {
                    input: 1_200,
                    output: 340,
                    cache_read: 18_000,
                    cache_write: 2_048,
                    cost_usd: Some(0.0425),
                    cost_estimated: false,
                }),
            },
        ),
        event(
            10,
            None,
            EventBody::TurnCompleted {
                turn_id: turn_id(),
                usage: Some(TurnUsage {
                    input: 900,
                    output: 120,
                    cost_estimated: false,
                    ..TurnUsage::default()
                }),
            },
        ),
        event(
            10,
            None,
            EventBody::TurnCompleted {
                turn_id: turn_id(),
                usage: None,
            },
        ),
        event(11, owner, EventBody::TurnInterrupted { turn_id: turn_id() }),
        event(
            12,
            owner,
            EventBody::ModelSwitched {
                model: "sonnet".into(),
            },
        ),
        event(
            13,
            None,
            EventBody::AccountSwitched {
                account_id: account_id(),
            },
        ),
        event(
            14,
            owner,
            EventBody::ProviderSwitched {
                provider: Provider::Codex,
                account_id: account_id(),
                model: "gpt-5-codex".into(),
            },
        ),
        event(
            15,
            None,
            EventBody::PrLinked {
                pr: pr(
                    PrState::Draft,
                    CiStatus::None,
                    ReviewStatus::None,
                    Mergeable::Unknown,
                ),
            },
        ),
        event(16, owner, EventBody::PrUnlinked { number: 42 }),
        event(
            17,
            None,
            EventBody::BranchCheckedOut {
                branch: "herder/spike".into(),
            },
        ),
        event(
            18,
            None,
            EventBody::TitleChanged {
                title: "Fix the auth tests".into(),
                source: TitleSource::Auto,
            },
        ),
        event(
            19,
            owner,
            EventBody::TitleChanged {
                title: "Flaky auth tests".into(),
                source: TitleSource::User,
            },
        ),
        event(
            20,
            owner,
            EventBody::TitleChanged {
                title: "Auth test timeouts".into(),
                source: TitleSource::AiRequested,
            },
        ),
        event(
            21,
            None,
            EventBody::SummaryChanged {
                summary: "Fixes the flaky auth tests; the fix is in review.".into(),
            },
        ),
        event(
            21,
            owner,
            EventBody::SessionPromoted {
                from_parent: SessionId::new("01J9AGENT"),
            },
        ),
        event(
            21,
            owner,
            EventBody::SessionForked {
                from_session: SessionId::new("01J9ORIGINAL"),
                from_host: HostId::new("01J9HOST2"),
            },
        ),
        event(
            22,
            None,
            EventBody::ArtifactPublished {
                title: "Settings screen".into(),
                attachment: Attachment {
                    attachment_id: AttachmentId::new("01J9ARTIFACT"),
                    media_type: FILE_MEDIA_TYPE.into(),
                    size: 48213,
                    name: Some("settings.png".into()),
                },
                version: None,
                url: Some("https://krowk.com/a/art_1".into()),
                expires_at: Some("2026-10-11T17:57:01Z".parse().unwrap()),
            },
        ),
        event(24, None, EventBody::ThreadLinked { thread: thread() }),
        event(
            25,
            owner,
            EventBody::ThreadLinked {
                thread: ThreadLink {
                    kind: BotKind::Telegram,
                    bot_id: BotId::new("tg"),
                    channel_id: "-1001234".into(),
                    thread_id: "42".into(),
                    url: None,
                },
            },
        ),
        event(
            23,
            None,
            EventBody::ArtifactPublished {
                title: "Customer report".into(),
                attachment: Attachment {
                    attachment_id: AttachmentId::new("01J9ARTIFACT2"),
                    media_type: FILE_MEDIA_TYPE.into(),
                    size: 512,
                    name: Some("customer-report.html".into()),
                },
                version: None,
                url: None,
                expires_at: None,
            },
        ),
        ServerMessage::Terminals {
            terminals: vec![
                Terminal {
                    terminal_id: terminal_id(),
                    purpose: TerminalPurpose::Shell {
                        session_id: session_id(),
                    },
                },
                Terminal {
                    terminal_id: TerminalId::new("01J9TERMINAL2"),
                    purpose: TerminalPurpose::Login {
                        account_id: AccountId::new("claude-work"),
                    },
                },
                Terminal {
                    terminal_id: TerminalId::new("01J9TERMINAL3"),
                    purpose: TerminalPurpose::Install {
                        provider: Provider::Cursor,
                    },
                },
            ],
        },
        ServerMessage::Providers {
            providers: vec![
                ProviderStatus {
                    provider: Provider::Claude,
                    installed: true,
                    version: Some("2.1.0 (Claude Code)".into()),
                    latest_version: Some("2.1.4".into()),
                    binary: Some("claude".into()),
                    can_install: true,
                    can_update: true,
                    models: vec![
                        ProviderModel {
                            id: "opus".into(),
                            name: "Claude Opus (latest)".into(),
                            detail: Some("Most capable".into()),
                        },
                        ProviderModel {
                            id: "claude-sonnet-5-5".into(),
                            name: "Claude Sonnet 5.5".into(),
                            detail: None,
                        },
                    ],
                },
                ProviderStatus {
                    provider: Provider::Gemini,
                    installed: false,
                    version: None,
                    latest_version: None,
                    binary: None,
                    can_install: false,
                    can_update: false,
                    models: Vec::new(),
                },
            ],
            needs: vec![HostNeed::DeveloperTools, HostNeed::Git, HostNeed::Github],
        },
    ];
    for (by, decision) in [
        (owner, ApprovalOutcome::Allow),
        (owner, ApprovalOutcome::Deny),
        (None, ApprovalOutcome::Expired),
    ] {
        messages.push(event(
            7,
            by,
            EventBody::ApprovalResolved {
                approval_id: ApprovalId::new("01J9APPROVAL"),
                decision,
                answered_by: Answerer::User,
            },
        ));
    }
    messages.extend(task_fixtures());
    messages.extend(resource_fixtures());
    messages.extend(project_fixtures());
    messages.extend(fleet_fixtures());
    messages.extend(skill_fixtures());
    for status in [
        SessionStatus::Idle,
        SessionStatus::Running,
        SessionStatus::WaitingForCapacity,
        SessionStatus::NeedsYou,
        SessionStatus::NeedsLogin,
        SessionStatus::Error,
        SessionStatus::Archived,
        SessionStatus::Moved,
    ] {
        messages.push(event(
            17,
            None,
            EventBody::SessionStatusChanged {
                status,
                retry_at: None,
            },
        ));
    }
    for class in [
        ErrorClass::LimitReached,
        ErrorClass::Unreachable,
        ErrorClass::Auth,
        ErrorClass::Transient,
        ErrorClass::Fatal,
    ] {
        messages.push(event(
            18,
            None,
            EventBody::TurnFailed {
                turn_id: turn_id(),
                error: TurnError {
                    class,
                    message: "provider said no".into(),
                },
            },
        ));
    }
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
        PermissionMode::FullAccess,
    ] {
        messages.push(event(19, owner, EventBody::PermissionModeChanged { mode }));
    }
    let pr_states = [
        pr(
            PrState::Open,
            CiStatus::Pending,
            ReviewStatus::Required,
            Mergeable::Clean,
        ),
        pr(
            PrState::Merged,
            CiStatus::Passing,
            ReviewStatus::Approved,
            Mergeable::Clean,
        ),
        pr(
            PrState::Closed,
            CiStatus::Failing,
            ReviewStatus::ChangesRequested,
            Mergeable::Conflicting,
        ),
    ];
    for pr in pr_states {
        messages.push(event(20, None, EventBody::PrUpdated { pr }));
    }
    messages.push(event(
        20,
        None,
        EventBody::PrUpdated {
            pr: PullRequest {
                head_sha: Some("4b825dc642cb6eb9a060e54bf8d69288fbee4904".into()),
                unresolved_threads: Some(2),
                ..pr(
                    PrState::Open,
                    CiStatus::Failing,
                    ReviewStatus::ChangesRequested,
                    Mergeable::Clean,
                )
            },
        },
    ));
    for reason in [
        FollowUpReason::CiFailed,
        FollowUpReason::CiPassed,
        FollowUpReason::Conflicting,
        FollowUpReason::ChangesRequested,
        FollowUpReason::Stalled,
    ] {
        let about_pr = reason != FollowUpReason::Stalled;
        let mut prompt = item(ItemBody::UserMessage {
            text: "Your pull request needs you.".into(),
            attachments: vec![],
        });
        prompt.follow_up = Some(FollowUp {
            reason,
            pr: about_pr.then_some(42),
            head_sha: about_pr.then(|| "4b825dc642cb6eb9a060e54bf8d69288fbee4904".into()),
        });
        messages.push(event(21, None, EventBody::ItemAdded { item: prompt }));
    }
    messages.push(ServerMessage::Accounts {
        accounts: [
            Provider::Claude,
            Provider::Codex,
            Provider::Cursor,
            Provider::Grok,
            Provider::Opencode,
            Provider::Gemini,
            Provider::Other("aider".into()),
        ]
        .into_iter()
        .map(|provider| Account {
            fallback: provider == Provider::Codex,
            config_dir: None,
            endpoint: (provider == Provider::Codex).then(|| "http://127.0.0.1:8317".into()),
            key_secret: (provider == Provider::Codex).then(|| "CLIPROXYAPI_KEY".parse().unwrap()),
            account_id: account_id(),
            label: format!("{} work", provider.as_str()),
            needs_login: (provider == Provider::Claude).then(at),
            hub_login: (provider == Provider::Gemini).then(|| "gemini-ada.json".into()),
            hub_proxy: false,
            provided_by_hub: (provider == Provider::Codex)
                .then(|| AccountId::new("vault-codex-ada")),
            provider,
            email: None,
            usage: vec![
                UsageWindow {
                    window: "five_hour".into(),
                    used_percent: 37.5,
                    resets_at: Some(at()),
                },
                UsageWindow {
                    window: "weekly".into(),
                    used_percent: 2.0,
                    resets_at: None,
                },
            ],
        })
        .collect(),
        failover: FailoverSettings { pin: true },
    });
    for code in [
        ErrorCode::BadRequest,
        ErrorCode::Forbidden,
        ErrorCode::NotFound,
        ErrorCode::Conflict,
        ErrorCode::Unsupported,
        ErrorCode::ReadOnly,
        ErrorCode::Internal,
        ErrorCode::AssertionRequired,
        ErrorCode::NeedsDeveloperTools,
        ErrorCode::NeedsGithub,
    ] {
        let error = ErrorInfo {
            code,
            message: "no".into(),
        };
        messages.push(ServerMessage::CommandRejected {
            command_id: CommandId::new("01J9COMMAND"),
            error: error.clone(),
        });
        messages.push(ServerMessage::Error {
            error,
            refusal: None,
        });
    }
    for refusal in [
        SignInRefusal::OtherPasskey {
            passkeys: vec![RefusedPasskey {
                label: "Ada".into(),
                aaguid: Some("bada5566-a7aa-401f-bd96-45619a55120d".into()),
            }],
        },
        SignInRefusal::UnknownPerson {
            owners: vec!["Ada".into()],
        },
        SignInRefusal::UserNotVerified,
    ] {
        messages.push(ServerMessage::Error {
            error: ErrorInfo {
                code: ErrorCode::Forbidden,
                message: "no".into(),
            },
            refusal: Some(refusal),
        });
    }
    messages.push(ServerMessage::Hello(ServerHello {
        protocol_version: PROTOCOL_VERSION,
        host_id: HostId::new("01J9HOST"),
        host_name: "build-box".into(),
        user_id: UserId::new("01J9MEMBER"),
        device_id: DeviceId::new("01J9DEVICE"),
        role: Role::Member,
        person_id: None,
        herder_version: None,
        addresses: Vec::new(),
        deflate: false,
    }));
    messages.extend(schedules::server());
    messages.extend(placement::server());
    messages.extend(
        schedules::results()
            .into_iter()
            .chain(schedules::integration_results())
            .chain(personal_agent::results())
            .chain(placement::results())
            .map(|result| ServerMessage::CommandAccepted {
                command_id: CommandId::new("01J9COMMAND"),
                result,
            }),
    );
    messages
}

/// Host lists and statuses of a hub: one empty, one with an online and an offline host.
fn fleet_fixtures() -> Vec<ServerMessage> {
    vec![
        ServerMessage::Hosts { hosts: Vec::new() },
        ServerMessage::Hosts {
            hosts: vec![
                FleetHost {
                    addresses: Vec::new(),
                    fingerprint: None,
                    host_id: HostId::new("01J9HOST"),
                    host_name: "devbox".into(),
                    online: true,
                    last_seen: at(),
                    usage: Some(HostUsage {
                        sessions: 12,
                        attachment_bytes: 340_000_000,
                        attachments_cap: Some(1 << 30),
                    }),
                    relay: true,
                },
                FleetHost {
                    addresses: Vec::new(),
                    fingerprint: None,
                    host_id: HostId::new("01J9HOST2"),
                    host_name: "laptop".into(),
                    online: false,
                    last_seen: at(),
                    usage: Some(HostUsage {
                        sessions: 3,
                        attachment_bytes: 0,
                        attachments_cap: None,
                    }),
                    relay: false,
                },
            ],
        },
        ServerMessage::HubStatus(HubStatus {
            sessions: 0,
            events: 0,
            storage_bytes: 4096,
            hosts: Vec::new(),
        }),
        ServerMessage::HubStatus(HubStatus {
            sessions: 3,
            events: 120,
            storage_bytes: 1_048_576,
            hosts: vec![
                HostReplication {
                    host_id: HostId::new("01J9HOST"),
                    sessions: 2,
                    events: 100,
                    last_event_at: Some(at()),
                    lag_ms: Some(42),
                },
                HostReplication {
                    host_id: HostId::new("01J9HOST2"),
                    sessions: 1,
                    events: 20,
                    last_event_at: Some(at()),
                    lag_ms: None,
                },
            ],
        }),
    ]
}

/// Skill library states, from none set to one with a failed pull, and session skills of
/// every source.
fn skill_fixtures() -> Vec<ServerMessage> {
    vec![
        ServerMessage::SkillsStatus(SkillsStatus {
            repo: None,
            head: None,
            last_pull: None,
            pull_error: None,
            skills: Vec::new(),
            reload: Vec::new(),
            accounts: Vec::new(),
        }),
        ServerMessage::SkillsStatus(SkillsStatus {
            repo: Some("https://github.com/you/herder-skills".into()),
            head: Some("4f2c1e9a".into()),
            last_pull: Some(at()),
            pull_error: Some("could not resolve host: github.com".into()),
            skills: vec![
                LibrarySkill {
                    name: "release-notes".into(),
                    description: "Writes release notes from merged PRs.".into(),
                    enabled: true,
                    providers: vec![Provider::Claude, Provider::Codex],
                },
                LibrarySkill {
                    name: "triage".into(),
                    description: "Labels new issues.".into(),
                    enabled: false,
                    providers: Vec::new(),
                },
            ],
            reload: vec![
                ProviderReload {
                    provider: Provider::Claude,
                    reload: SkillReload::Live,
                },
                ProviderReload {
                    provider: Provider::Cursor,
                    reload: SkillReload::NextTurn,
                },
                ProviderReload {
                    provider: Provider::Codex,
                    reload: SkillReload::NextSession,
                },
            ],

            accounts: vec![AccountSkills {
                account_id: AccountId::new("work"),
                skills: vec![SessionSkill {
                    name: "pdf".into(),
                    description: "Reads and writes PDF files.".into(),
                    source: SkillSource::Account,
                    path: Some("skills/synced/pdf".into()),
                }],
            }],
        }),
        ServerMessage::SessionSkills {
            session_id: SessionId::new("01J9SESSION"),
            skills: vec![
                SessionSkill {
                    name: "deploy".into(),
                    description: "Deploys the web app.".into(),
                    source: SkillSource::Project,
                    path: Some("web/.claude/skills/deploy".into()),
                },
                SessionSkill {
                    name: "release-notes".into(),
                    description: "Writes release notes from merged PRs.".into(),
                    source: SkillSource::Library,
                    path: None,
                },
            ],
        },
        ServerMessage::SessionSkills {
            session_id: SessionId::new("01J9SESSION"),
            skills: Vec::new(),
        },
    ]
}

/// Project lists: one empty, one with a remote project with settings and a local one without.
fn project_fixtures() -> Vec<ServerMessage> {
    vec![
        ServerMessage::Projects {
            projects: Vec::new(),
        },
        ServerMessage::Projects {
            projects: vec![
                Project {
                    project_id: ProjectId::new("github.com/herder-sh/herder"),
                    name: "herder".into(),
                    paths: vec!["/home/dev/herder".into(), "/srv/herder".into()],
                    remote: Some("git@github.com:herder-sh/herder.git".into()),
                    default_permission_mode: Some(PermissionMode::AutoEdit),
                    default_account: Some(AccountId::new("01J9ACCOUNT")),
                    setup_command: Some("cargo fetch".into()),
                    icon: Some(
                        "5f1d5c3b2a7e9e0c4b1f8a6d3e2c1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a0".into(),
                    ),
                    icon_uploaded: true,
                    icon_background: Some("#ffffff".into()),
                    private_artifacts: true,
                },
                Project {
                    project_id: ProjectId::local(&HostId::new("01J9HOST"), "/home/dev/scratch"),
                    name: "scratch".into(),
                    paths: vec!["/home/dev/scratch".into()],
                    remote: None,
                    default_permission_mode: None,
                    default_account: None,
                    setup_command: None,
                    icon: None,
                    icon_uploaded: false,
                    icon_background: None,
                    private_artifacts: false,
                },
            ],
        },
    ]
}

/// Host and session resource messages, with every constraint and container state.
fn resource_fixtures() -> Vec<ServerMessage> {
    let host = |pressure, constraint| {
        ServerMessage::HostResources(HostResources {
            cpu_cores: 16,
            cpu_percent: 62.5,
            load_1m: 9.25,
            memory_total_bytes: 64 << 30,
            memory_available_bytes: 12 << 30,
            pressure,
            running_turns: 4,
            max_turns: 4,
            waiting_turns: 2,
            constraint,
        })
    };
    let pressure = || Pressure {
        cpu_some: 31.5,
        memory_some: 4.0,
        memory_full: 0.5,
        io_some: 12.25,
    };
    let mut messages = vec![host(None, None)];
    for constraint in [
        Constraint::MaxTurns,
        Constraint::Memory,
        Constraint::Load,
        Constraint::Pressure,
    ] {
        messages.push(host(Some(pressure()), Some(constraint)));
    }
    let containers = [
        ContainerState::Created,
        ContainerState::Running,
        ContainerState::Paused,
        ContainerState::Restarting,
        ContainerState::Removing,
        ContainerState::Exited,
        ContainerState::Dead,
    ]
    .into_iter()
    .enumerate()
    .map(|(n, state)| Container {
        id: format!("4f3c2b1a0e9d{n}"),
        name: format!("herder-p2c-1-db-{n}"),
        compose_project: (n % 2 == 0).then(|| "herder-p2c-1".to_owned()),
        image: "postgres:17".into(),
        state,
    })
    .collect();
    messages.push(ServerMessage::SessionResources {
        session_id: SessionId::new("01J9SESSION"),
        usage: SessionUsage {
            cpu_percent: 18.75,
            memory_bytes: 3 << 30,
            processes: 42,
            containers,
        },
    });
    messages.push(ServerMessage::SessionResources {
        session_id: SessionId::new("01J9SESSION"),
        usage: SessionUsage {
            cpu_percent: 0.0,
            memory_bytes: 0,
            processes: 0,
            containers: Vec::new(),
        },
    });
    messages
}

/// Events of a task: a child session, its parent's journal, and routed approvals and questions.
fn task_fixtures() -> Vec<ServerMessage> {
    let primary = || SessionId::new("01J9PRIMARY");
    let child = || SessionId::new("01J9SESSION");
    let turn_id = || TurnId::new("01J9TURN");
    let approval_id = || ApprovalId::new("01J9APPROVAL");
    let question_id = || QuestionId::new("01J9QUESTION");
    let owner = Some("01J9OWNER");
    let in_primary = |seq, body| {
        ServerMessage::Event(Event {
            session_id: primary(),
            seq,
            at: at(),
            by: None,
            body,
        })
    };
    let mut messages = vec![
        event(
            1,
            owner,
            EventBody::SessionCreated {
                repo: "/home/dev/herder".into(),
                worktree: "/home/dev/herder-p0-6-store".into(),
                branch: Some("p0-6-store".into()),
                provider: Provider::Claude,
                account_id: AccountId::new("01J9ACCOUNT"),
                model: "opus".into(),
                permission_mode: PermissionMode::AutoEdit,
                parent: Some(primary()),
                parent_host: None,
                task: Some("Store migration".into()),
                failover_pin: None,
                chat: false,
                origin: None,
                personal_agent: None,
                schedule_run: None,
            },
        ),
        in_primary(
            4,
            EventBody::ChildSpawned {
                child_session_id: child(),
                host_id: None,
                task: "Store migration".into(),
            },
        ),
        in_primary(
            5,
            EventBody::ChildSpawned {
                child_session_id: SessionId::new("01J9REMOTE"),
                host_id: Some(HostId::new("01J9MAC")),
                task: "Build the Mac app".into(),
            },
        ),
        ServerMessage::Event(Event {
            session_id: SessionId::new("01J9REMOTE"),
            seq: 1,
            at: at(),
            by: Some(UserId::new("01J9PEER")),
            body: EventBody::SessionCreated {
                repo: "/Users/dev/herder".into(),
                worktree: "/Users/dev/herder-mac".into(),
                branch: Some("herder/mac".into()),
                provider: Provider::Claude,
                account_id: AccountId::new("01J9ACCOUNT"),
                model: "opus".into(),
                permission_mode: PermissionMode::Ask,
                parent: Some(primary()),
                parent_host: Some(HostId::new("01J9HOST")),
                task: Some("Build the Mac app".into()),
                failover_pin: None,
                chat: false,
                origin: None,
                personal_agent: None,
                schedule_run: None,
            },
        }),
        ServerMessage::Event(Event {
            session_id: SessionId::new("01J9CHAT"),
            seq: 1,
            at: at(),
            by: Some(UserId::new("01J9OWNER")),
            body: EventBody::SessionCreated {
                repo: "/home/dev/.local/share/herder/chats/1a2b3c4d".into(),
                worktree: "/home/dev/.local/share/herder/chats/1a2b3c4d".into(),
                branch: None,
                provider: Provider::Claude,
                account_id: AccountId::new("01J9ACCOUNT"),
                model: "opus".into(),
                permission_mode: PermissionMode::Ask,
                parent: None,
                parent_host: None,
                task: None,
                failover_pin: None,
                chat: true,
                origin: Some(SessionOrigin {
                    bot_id: BotId::new("trash-can"),
                    kind: BotKind::Telegram,
                    by: "Ada".into(),
                    place: BotPlace::Direct,
                }),
                personal_agent: None,
                schedule_run: None,
            },
        }),
        in_primary(
            9,
            EventBody::ChildReported {
                child_session_id: child(),
                turn_id: turn_id(),
                summary: "Added the parent column.".into(),
            },
        ),
        event(
            2,
            None,
            EventBody::ApprovalRequested {
                approval_id: approval_id(),
                turn_id: turn_id(),
                tool_call_id: ItemId::new("01J9ITEM"),
                summary: "Run cargo test".into(),
                routed_to: Route::Primary,
                reason: None,
                secret: None,
                secret_request: None,
            },
        ),
        event(
            3,
            None,
            EventBody::ApprovalResolved {
                approval_id: approval_id(),
                decision: ApprovalOutcome::Allow,
                answered_by: Answerer::Primary {
                    session_id: primary(),
                },
            },
        ),
        event(
            4,
            None,
            EventBody::QuestionAsked {
                question_id: question_id(),
                turn_id: turn_id(),
                text: "Which database should the migration target?".into(),
                choices: vec![],
                multi_select: false,
                routed_to: Route::Primary,
                reason: None,
            },
        ),
        event(
            5,
            None,
            EventBody::QuestionAnswered {
                question_id: question_id(),
                answer: Answer::Text {
                    text: "SQLite only".into(),
                },
                answered_by: Answerer::Primary {
                    session_id: primary(),
                },
            },
        ),
        event(
            6,
            None,
            EventBody::QuestionAsked {
                question_id: question_id(),
                turn_id: turn_id(),
                text: "Force-push the branch?".into(),
                choices: vec!["Yes".into(), "No".into()],
                multi_select: false,
                routed_to: Route::User,
                reason: Some(EscalationReason::ExceedsAuthority),
            },
        ),
        event(
            7,
            owner,
            EventBody::QuestionAnswered {
                question_id: question_id(),
                answer: Answer::Choice { index: 1 },
                answered_by: Answerer::User,
            },
        ),
        event(
            8,
            None,
            EventBody::QuestionAsked {
                question_id: question_id(),
                turn_id: turn_id(),
                text: "Which checks should run?".into(),
                choices: vec!["Lint".into(), "Tests".into(), "Docs".into()],
                multi_select: true,
                routed_to: Route::User,
                reason: None,
            },
        ),
        event(
            9,
            owner,
            EventBody::QuestionAnswered {
                question_id: question_id(),
                answer: Answer::Choices {
                    indices: vec![0, 1],
                },
                answered_by: Answerer::User,
            },
        ),
    ];
    for (reason, note) in [
        (
            EscalationReason::MarkedByPrimary,
            Some("This drops the **production** table; your call."),
        ),
        (EscalationReason::ExceedsAuthority, None),
        (EscalationReason::Timeout, None),
    ] {
        let note = note.map(str::to_owned);
        messages.push(event(
            8,
            None,
            EventBody::QuestionEscalated {
                question_id: question_id(),
                reason,
                note: note.clone(),
            },
        ));
        messages.push(event(
            8,
            None,
            EventBody::ApprovalEscalated {
                approval_id: approval_id(),
                reason,
                note,
            },
        ));
    }
    messages
}

fn assert_round_trips<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
    let text = serde_json::to_string(value).unwrap();
    let back: T = serde_json::from_str(&text).unwrap();
    assert_eq!(&back, value, "round trip changed {text}");
}

#[test]
fn every_client_message_round_trips() {
    client_fixtures().iter().for_each(assert_round_trips);
}

#[test]
fn every_server_message_round_trips() {
    server_fixtures().iter().for_each(assert_round_trips);
}

fn assert_valid<T: Serialize>(schema: &schemars::Schema, messages: &[T]) {
    let validator = jsonschema::validator_for(schema.as_value()).unwrap();
    for message in messages {
        let value = serde_json::to_value(message).unwrap();
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{value} violates schema: {errors:?}");
    }
}

#[test]
fn every_message_matches_its_schema() {
    assert_valid(&client_schema(), &client_fixtures());
    assert_valid(&server_schema(), &server_fixtures());
}

/// Every `type` tag and enum string the schema allows, so a missing fixture fails the build.
fn schema_names(value: &Value, names: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(tag)) = map.get("const") {
                names.insert(tag.clone());
            }
            if let Some(Value::Array(values)) = map.get("enum") {
                names.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            map.values().for_each(|v| schema_names(v, names));
        }
        Value::Array(values) => values.iter().for_each(|v| schema_names(v, names)),
        _ => {}
    }
}

fn fixture_strings(value: &Value, strings: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => {
            strings.insert(s.clone());
        }
        Value::Object(map) => map.values().for_each(|v| fixture_strings(v, strings)),
        Value::Array(values) => values.iter().for_each(|v| fixture_strings(v, strings)),
        _ => {}
    }
}

fn assert_covered<T: Serialize>(schema: &schemars::Schema, messages: &[T]) {
    let mut names = BTreeSet::new();
    schema_names(schema.as_value(), &mut names);
    let mut strings = BTreeSet::new();
    for message in messages {
        fixture_strings(&serde_json::to_value(message).unwrap(), &mut strings);
    }
    let missing: Vec<_> = names.difference(&strings).collect();
    assert!(missing.is_empty(), "no round-trip fixture for {missing:?}");
}

#[test]
fn fixtures_cover_every_variant_and_enum_value() {
    assert_covered(&client_schema(), &client_fixtures());
    assert_covered(&server_schema(), &server_fixtures());
}

fn assert_schema_snapshot(file: &str, schema: &schemars::Schema) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join(file);
    let generated = serde_json::to_string_pretty(schema).unwrap() + "\n";
    if std::env::var_os("HERDER_UPDATE_SCHEMA").is_some() {
        std::fs::write(&path, &generated).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "schema/{file} is out of date with the Rust types. This is a protocol contract change: \
         review it, then run `HERDER_UPDATE_SCHEMA=1 cargo test -p herder-protocol` and commit the diff."
    );
}

#[test]
fn client_schema_matches_snapshot() {
    assert_schema_snapshot("client_message.json", &client_schema());
}

#[test]
fn server_schema_matches_snapshot() {
    assert_schema_snapshot("server_message.json", &server_schema());
}

#[test]
fn wire_shape_is_tagged_and_nested() {
    let message = event(
        3,
        Some("01J9OWNER"),
        EventBody::ItemAdded {
            item: item(ItemBody::UserMessage {
                text: "hi".into(),
                attachments: Vec::new(),
            }),
        },
    );
    assert_eq!(
        serde_json::to_value(&message).unwrap(),
        json!({
            "type": "event",
            "session_id": "01J9SESSION",
            "seq": 3,
            "at": "2026-10-02T12:00:00Z",
            "by": "01J9OWNER",
            "body": {
                "type": "item_added",
                "item": {
                    "id": "01J9ITEM",
                    "turn_id": "01J9TURN",
                    "body": { "type": "user_message", "text": "hi" }
                }
            }
        })
    );
    let input = command(CommandBody::TerminalInput {
        terminal_id: TerminalId::new("01J9TERMINAL"),
        data: Bytes(b"ls\r".to_vec()),
    });
    assert_eq!(
        serde_json::to_value(&input).unwrap()["body"]["data"],
        "bHMN"
    );
}

#[test]
fn a_sign_in_refusal_says_why_beside_its_error() {
    let refused = ServerMessage::Error {
        error: ErrorInfo {
            code: ErrorCode::Forbidden,
            message: "this daemon knows you by another passkey".into(),
        },
        refusal: Some(SignInRefusal::OtherPasskey {
            passkeys: vec![RefusedPasskey {
                label: "Ada".into(),
                aaguid: Some("bada5566-a7aa-401f-bd96-45619a55120d".into()),
            }],
        }),
    };
    let wire = json!({
        "type": "error",
        "error": { "code": "forbidden", "message": "this daemon knows you by another passkey" },
        "refusal": {
            "reason": "other_passkey",
            "passkeys": [{ "label": "Ada", "aaguid": "bada5566-a7aa-401f-bd96-45619a55120d" }]
        }
    });
    assert_eq!(serde_json::to_value(&refused).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<ServerMessage>(wire).unwrap(),
        refused
    );
    assert_eq!(
        serde_json::to_value(SignInRefusal::UnknownPerson {
            owners: vec!["Ada".into()]
        })
        .unwrap(),
        json!({ "reason": "unknown_person", "owners": ["Ada"] })
    );
    assert_eq!(
        serde_json::to_value(SignInRefusal::UserNotVerified).unwrap(),
        json!({ "reason": "user_not_verified" })
    );
    // Any other error has no refusal, and says nothing of one.
    let plain: ServerMessage = serde_json::from_value(json!({
        "type": "error",
        "error": { "code": "bad_request", "message": "no" }
    }))
    .unwrap();
    assert!(matches!(plain, ServerMessage::Error { refusal: None, .. }));
}

#[test]
fn unknown_tags_decode_to_unknown() {
    let message: ServerMessage =
        serde_json::from_value(json!({ "type": "future", "x": 1 })).unwrap();
    assert_eq!(message, ServerMessage::Unknown);

    let message: ServerMessage = serde_json::from_value(json!({
        "type": "event",
        "session_id": "s",
        "seq": 1,
        "at": "2026-10-02T12:00:00Z",
        "body": { "type": "future_event", "x": 1 },
        "future_field": true
    }))
    .unwrap();
    let ServerMessage::Event(event) = message else {
        panic!("expected an event");
    };
    assert_eq!(event.body, EventBody::Unknown);

    let body: EventBody = serde_json::from_value(json!({
        "type": "item_added",
        "item": { "id": "i", "turn_id": "t", "body": { "type": "image" } }
    }))
    .unwrap();
    assert_eq!(
        body,
        EventBody::ItemAdded {
            item: Item {
                agent_message: None,
                follow_up: None,
                parent_call_id: None,
                id: ItemId::new("i"),
                turn_id: TurnId::new("t"),
                body: ItemBody::Unknown,
            }
        }
    );

    let status: SessionStatus = serde_json::from_value(json!("paused")).unwrap();
    assert_eq!(status, SessionStatus::Unknown);
}

#[test]
fn remote_parent_and_child_host_are_on_the_wire_only_when_set() {
    let created = |parent_host: Option<HostId>| EventBody::SessionCreated {
        repo: "/r".into(),
        worktree: "/w".into(),
        branch: Some("b".into()),
        provider: Provider::Claude,
        account_id: AccountId::new("a"),
        model: "opus".into(),
        permission_mode: PermissionMode::Ask,
        parent: Some(SessionId::new("p")),
        parent_host,
        task: None,
        failover_pin: None,
        chat: false,
        origin: None,
        personal_agent: None,
        schedule_run: None,
    };
    let spawned = |host_id: Option<HostId>| EventBody::ChildSpawned {
        child_session_id: SessionId::new("c"),
        host_id,
        task: "t".into(),
    };

    let remote = created(Some(HostId::new("mac")));
    assert_eq!(serde_json::to_value(&remote).unwrap()["parent_host"], "mac");
    assert_round_trips(&remote);
    let local = serde_json::to_value(created(None)).unwrap();
    assert!(local.get("parent_host").is_none(), "{local}");

    let remote = spawned(Some(HostId::new("mac")));
    assert_eq!(serde_json::to_value(&remote).unwrap()["host_id"], "mac");
    assert_round_trips(&remote);
    let local = serde_json::to_value(spawned(None)).unwrap();
    assert!(local.get("host_id").is_none(), "{local}");
}

#[test]
fn events_without_task_fields_decode_as_top_level_and_user_routed() {
    let body: EventBody = serde_json::from_value(json!({
        "type": "session_created",
        "repo": "/r",
        "worktree": "/w",
        "branch": "b",
        "provider": "claude",
        "account_id": "a",
        "model": "opus",
        "permission_mode": "ask"
    }))
    .unwrap();
    let EventBody::SessionCreated {
        parent,
        parent_host,
        task,
        failover_pin,
        ..
    } = body
    else {
        panic!("expected session_created");
    };
    assert_eq!((parent, parent_host, task), (None, None, None));
    assert_eq!(failover_pin, None);

    let pr: PullRequest = serde_json::from_value(json!({
        "number": 1,
        "url": "u",
        "title": "t",
        "state": "open",
        "ci": "none",
        "review": "none",
        "mergeable": "unknown"
    }))
    .unwrap();
    assert_eq!(pr.head_branch, None);
    assert_eq!(pr.head_sha, None);
    assert_eq!(pr.unresolved_threads, None);

    let body: EventBody = serde_json::from_value(json!({
        "type": "approval_requested",
        "approval_id": "ap",
        "turn_id": "t",
        "tool_call_id": "i",
        "summary": "Run it"
    }))
    .unwrap();
    let EventBody::ApprovalRequested {
        routed_to, reason, ..
    } = body
    else {
        panic!("expected approval_requested");
    };
    assert_eq!((routed_to, reason), (Route::User, None));

    let body: EventBody = serde_json::from_value(json!({
        "type": "approval_resolved",
        "approval_id": "ap",
        "decision": "allow"
    }))
    .unwrap();
    let EventBody::ApprovalResolved { answered_by, .. } = body else {
        panic!("expected approval_resolved");
    };
    assert_eq!(answered_by, Answerer::User);
}

#[test]
fn optional_fields_may_be_absent() {
    let body: EventBody = serde_json::from_value(json!({
        "type": "approval_escalated",
        "approval_id": "ap",
        "reason": "timeout"
    }))
    .unwrap();
    let EventBody::ApprovalEscalated { note, .. } = body else {
        panic!("expected approval_escalated");
    };
    assert_eq!(note, None);

    let body: EventBody = serde_json::from_value(json!({
        "type": "question_escalated",
        "question_id": "q",
        "reason": "timeout"
    }))
    .unwrap();
    let EventBody::QuestionEscalated { note, .. } = body else {
        panic!("expected question_escalated");
    };
    assert_eq!(note, None);

    let message: ClientMessage = serde_json::from_value(json!({
        "type": "hello",
        "protocol_version": PROTOCOL_VERSION,
        "client": "c",
        "resume": []
    }))
    .unwrap();
    let ClientMessage::Hello(hello) = message else {
        panic!("expected a hello");
    };
    assert_eq!(hello.pairing_code, None);

    let message: ServerMessage = serde_json::from_value(json!({
        "type": "hello",
        "protocol_version": PROTOCOL_VERSION,
        "host_id": "h",
        "host_name": "build-box",
        "user_id": "u",
        "device_id": "d",
        "role": "owner"
    }))
    .unwrap();
    let ServerMessage::Hello(hello) = message else {
        panic!("expected a hello");
    };
    assert_eq!(hello.addresses, Vec::<String>::new());
    assert_eq!(
        serde_json::to_value(ServerMessage::Hello(hello)).unwrap()["addresses"],
        serde_json::Value::Null
    );

    let message: ServerMessage = serde_json::from_value(json!({
        "type": "terminal_closed",
        "terminal_id": "t"
    }))
    .unwrap();
    assert_eq!(
        message,
        ServerMessage::TerminalClosed {
            terminal_id: TerminalId::new("t"),
            exit_code: None
        }
    );
}

#[test]
fn fork_and_hub_status_wire_shape() {
    let fork = serde_json::to_value(command(CommandBody::ForkSession {
        session_id: SessionId::new("s"),
        account_id: None,
        relay: None,
    }))
    .unwrap();
    assert_eq!(
        fork["body"],
        json!({"type": "fork_session", "session_id": "s"})
    );
    let relayed = serde_json::to_value(command(CommandBody::ForkSession {
        session_id: SessionId::new("s"),
        account_id: None,
        relay: Some(Relay {
            host_id: HostId::new("h"),
            project_id: ProjectId::new("p"),
        }),
    }))
    .unwrap();
    assert_eq!(
        relayed["body"],
        json!({"type": "fork_session", "session_id": "s", "relay": {"host_id": "h", "project_id": "p"}})
    );
    let upload = serde_json::to_value(command(CommandBody::UploadHistory {
        session_id: SessionId::new("s"),
        part: HistoryPart::Events { events: Vec::new() },
    }))
    .unwrap();
    assert_eq!(
        upload["body"],
        json!({"type": "upload_history", "session_id": "s", "part": {"type": "events", "events": []}})
    );
    let status: ServerMessage = serde_json::from_value(json!({
        "type": "hub_status",
        "sessions": 1,
        "events": 2,
        "storage_bytes": 3,
        "hosts": [{"host_id": "h", "sessions": 1, "events": 2}]
    }))
    .unwrap();
    let ServerMessage::HubStatus(status) = status else {
        panic!("expected a hub status");
    };
    assert_eq!(
        status.hosts,
        [HostReplication {
            host_id: HostId::new("h"),
            sessions: 1,
            events: 2,
            last_event_at: None,
            lag_ms: None,
        }]
    );
}

#[test]
fn skills_wire_shape() {
    let put = serde_json::to_value(command(CommandBody::PutSkill {
        name: "deploy".into(),
        files: vec![SkillFile {
            path: "SKILL.md".into(),
            data: Bytes(b"hi".to_vec()),
            executable: false,
        }],
    }))
    .unwrap();
    assert_eq!(
        put["body"],
        json!({"type": "put_skill", "name": "deploy", "files": [
            {"path": "SKILL.md", "data": "aGk=", "executable": false},
        ]})
    );
    let import: ClientMessage = serde_json::from_value(json!({
        "type": "command", "id": "c", "body": {"type": "import_skill", "git_url": "u"},
    }))
    .unwrap();
    assert_eq!(
        import,
        ClientMessage::Command(Command {
            id: CommandId::new("c"),
            body: CommandBody::ImportSkill {
                git_url: "u".into(),
                path: None,
            },
            trace: None,
        })
    );
    let file: SkillFile = serde_json::from_value(json!({"path": "a.md", "data": ""})).unwrap();
    assert!(!file.executable);
    assert_eq!(
        serde_json::to_value(command(CommandBody::PullSkills)).unwrap()["body"],
        json!({"type": "pull_skills"})
    );

    let status: ServerMessage = serde_json::from_value(json!({
        "type": "skills_status", "skills": [], "reload": [],
    }))
    .unwrap();
    let ServerMessage::SkillsStatus(status) = status else {
        panic!("expected a skills status");
    };
    assert_eq!(
        (status.repo, status.head, status.last_pull),
        (None, None, None)
    );
    assert!(status.accounts.is_empty());
    let skills: ServerMessage = serde_json::from_value(json!({
        "type": "session_skills", "session_id": "s", "skills": [
            {"name": "deploy", "description": "d", "source": "library"},
        ],
    }))
    .unwrap();
    assert_eq!(
        skills,
        ServerMessage::SessionSkills {
            session_id: SessionId::new("s"),
            skills: vec![SessionSkill {
                name: "deploy".into(),
                description: "d".into(),
                source: SkillSource::Library,
                path: None,
            }],
        }
    );
}

#[test]
fn skill_names_follow_the_agent_skills_format() {
    for name in [
        "pdf",
        "release-notes",
        "a1-b2",
        &"a".repeat(MAX_SKILL_NAME_CHARS),
    ] {
        assert!(is_valid_skill_name(name), "{name}");
    }
    for name in [
        "",
        "Release",
        "-pdf",
        "pdf-",
        "re--lease",
        "a_b",
        "a/b",
        "..",
        "ünï",
        &"a".repeat(MAX_SKILL_NAME_CHARS + 1),
    ] {
        assert!(!is_valid_skill_name(name), "{name}");
    }
}

#[test]
fn resource_optional_fields_may_be_absent() {
    let message: ServerMessage = serde_json::from_value(json!({
        "type": "host_resources",
        "cpu_cores": 4,
        "cpu_percent": 10.0,
        "load_1m": 0.5,
        "memory_total_bytes": 1024,
        "memory_available_bytes": 512,
        "running_turns": 0,
        "max_turns": 1,
        "waiting_turns": 0
    }))
    .unwrap();
    let ServerMessage::HostResources(host) = message else {
        panic!("expected host_resources");
    };
    assert_eq!((host.pressure, host.constraint), (None, None));

    let container: Container = serde_json::from_value(json!({
        "id": "c",
        "name": "n",
        "image": "i",
        "state": "running"
    }))
    .unwrap();
    assert_eq!(container.compose_project, None);
}

#[test]
fn project_optional_fields_may_be_absent() {
    let message: ServerMessage = serde_json::from_value(json!({
        "type": "sessions",
        "sessions": [{
            "session_id": "s",
            "head_seq": 3,
            "status": "idle",
            "account_id": "a",
            "children_need_you": 0
        }]
    }))
    .unwrap();
    let ServerMessage::Sessions { sessions } = message else {
        panic!("expected sessions");
    };
    let head = &sessions[0];
    assert_eq!(
        (&head.project_id, &head.parent, &head.task, &head.title),
        (&None, &None, &None, &None)
    );

    let command: CommandBody = serde_json::from_value(json!({
        "type": "create_session",
        "repo": "/r"
    }))
    .unwrap();
    assert_eq!(
        command,
        CommandBody::CreateSession {
            repo: Some("/r".into()),
            project_id: None,
            branch: None,
            account_id: None,
            provider: None,
            model: None,
            permission_mode: None,
            failover_pin: None,
            chat: false,
        }
    );

    let project: Project = serde_json::from_value(json!({
        "project_id": "github.com/org/repo",
        "name": "repo",
        "paths": ["/r"]
    }))
    .unwrap();
    assert_eq!(
        (
            project.default_permission_mode,
            project.default_account,
            project.setup_command,
            project.icon,
            project.icon_uploaded,
            project.icon_background
        ),
        (None, None, None, None, false, None)
    );

    let command: CommandBody = serde_json::from_value(json!({
        "type": "set_project_settings",
        "project_id": "github.com/org/repo"
    }))
    .unwrap();
    assert_eq!(
        command,
        CommandBody::SetProjectSettings {
            project_id: ProjectId::new("github.com/org/repo"),
            name: None,
            default_permission_mode: None,
            default_account: None,
            setup_command: None,
            icon_background: None,
            private_artifacts: false,
        }
    );

    let remove = CommandBody::RemoveProject {
        project_id: ProjectId::new("github.com/org/repo"),
    };
    assert_eq!(
        serde_json::to_value(&remove).unwrap(),
        json!({ "type": "remove_project", "project_id": "github.com/org/repo" })
    );

    let icon = CommandBody::GetProjectIcon {
        project_id: ProjectId::new("github.com/org/repo"),
    };
    assert_eq!(
        serde_json::to_value(&icon).unwrap(),
        json!({ "type": "get_project_icon", "project_id": "github.com/org/repo" })
    );
    let set = CommandBody::SetProjectIcon {
        project_id: ProjectId::new("github.com/org/repo"),
        icon: Some(Image {
            media_type: "image/png".into(),
            data: Bytes(b"png".to_vec()),
        }),
    };
    let wire = json!({
        "type": "set_project_icon",
        "project_id": "github.com/org/repo",
        "icon": { "media_type": "image/png", "data": "cG5n" }
    });
    assert_eq!(serde_json::to_value(&set).unwrap(), wire);
    assert_eq!(serde_json::from_value::<CommandBody>(wire).unwrap(), set);
    let clear = CommandBody::SetProjectIcon {
        project_id: ProjectId::new("github.com/org/repo"),
        icon: None,
    };
    let wire = json!({ "type": "set_project_icon", "project_id": "github.com/org/repo" });
    assert_eq!(serde_json::to_value(&clear).unwrap(), wire);
    assert_eq!(serde_json::from_value::<CommandBody>(wire).unwrap(), clear);

    let icon = CommandResult::ProjectIcon {
        icon: "ab12".into(),
        media_type: "image/png".into(),
        data: Bytes(b"png".to_vec()),
    };
    assert_eq!(
        serde_json::to_value(&icon).unwrap(),
        json!({ "type": "project_icon", "icon": "ab12", "media_type": "image/png", "data": "cG5n" })
    );
}

#[test]
fn bots_and_thread_links_have_their_wire_form() {
    let put = CommandBody::PutBot {
        bot: Box::new(telegram_bot()),
    };
    let wire = json!({
        "type": "put_bot",
        "bot": {
            "bot_id": "tg",
            "kind": "telegram",
            "name": "herder",
            "token": "TELEGRAM_TOKEN",
            "defaults": {}
        }
    });
    assert_eq!(serde_json::to_value(&put).unwrap(), wire);
    // A bot without its optional parts may leave out `defaults` too.
    let mut bare = wire.clone();
    bare["bot"].as_object_mut().unwrap().remove("defaults");
    assert_eq!(serde_json::from_value::<CommandBody>(bare).unwrap(), put);

    let user: BotUser = serde_json::from_value(json!({
        "external_user_id": "U1",
        "display_name": "Ada"
    }))
    .unwrap();
    assert!(!(user.dm || user.channels || user.approve || user.notify || user.owner));
    assert_eq!(user.user_id, None);
    let linked = BotUser {
        user_id: Some(UserId::new("ada")),
        ..user
    };
    assert_eq!(
        serde_json::to_value(&linked).unwrap(),
        json!({
            "external_user_id": "U1",
            "display_name": "Ada",
            "dm": false,
            "channels": false,
            "approve": false,
            "notify": false,
            "owner": false,
            "user_id": "ada"
        })
    );

    let linked = EventBody::ThreadLinked { thread: thread() };
    assert_eq!(
        serde_json::to_value(&linked).unwrap(),
        json!({
            "type": "thread_linked",
            "thread": {
                "kind": "slack",
                "bot_id": "trash-can",
                "channel_id": "C012AB3CD",
                "thread_id": "1730000000.000100",
                "url": "https://acme.slack.com/archives/C012AB3CD/p1730000000000100"
            }
        })
    );
    let kind: BotKind = serde_json::from_value(json!("discord")).unwrap();
    assert_eq!(kind, BotKind::Unknown);
    let state: BotState = serde_json::from_value(json!("rate_limited")).unwrap();
    assert_eq!(state, BotState::Unknown);
}

#[test]
fn provider_logins_have_their_wire_form() {
    assert_eq!(
        serde_json::to_value(CommandBody::StartProviderLogin {
            provider: Provider::Codex,
            name: None,
        })
        .unwrap(),
        json!({ "type": "start_provider_login", "provider": "codex" })
    );
    // Signing an existing login in again names it.
    assert_eq!(
        serde_json::from_value::<CommandBody>(json!({
            "type": "start_provider_login",
            "provider": "claude",
            "name": "claude-ada@example.com.json",
        }))
        .unwrap(),
        CommandBody::StartProviderLogin {
            provider: Provider::Claude,
            name: Some("claude-ada@example.com.json".into()),
        }
    );
    let login: ProviderLogin = serde_json::from_value(json!({
        "name": "claude-ada@example.com.json",
        "provider": "claude",
        "state": "cooling_down",
        "pin": "claude-ada-example-com",
    }))
    .unwrap();
    assert_eq!(login.label, None);
    assert!(!login.fallback);
    assert!(login.usage.is_empty());
    assert_eq!(
        serde_json::to_value(CommandBody::SetProviderLogin {
            name: "claude-ada@example.com.json".into(),
            label: Some(String::new()),
            fallback: None,
        })
        .unwrap(),
        json!({
            "type": "set_provider_login",
            "name": "claude-ada@example.com.json",
            "label": "",
        })
    );
    assert_eq!(login.until, None);
    assert_eq!(login.state, ProviderLoginState::CoolingDown);
}

#[test]
fn hub_link_commands_have_their_wire_form() {
    assert_eq!(
        serde_json::to_value(CommandBody::GetHubLink).unwrap(),
        json!({ "type": "get_hub_link" })
    );
    assert_eq!(
        serde_json::to_value(CommandBody::UnlinkHub).unwrap(),
        json!({ "type": "unlink_hub" })
    );
    let link = CommandBody::LinkHub {
        addresses: vec!["hub.lan:7447".into()],
        fingerprint: "ab".into(),
        pairing_code: "ABCDE-FGHJK".into(),
        backup: true,
        secrets: true,
    };
    assert_eq!(
        serde_json::to_value(&link).unwrap(),
        json!({
            "type": "link_hub",
            "addresses": ["hub.lan:7447"],
            "fingerprint": "ab",
            "pairing_code": "ABCDE-FGHJK",
            "backup": true,
            "secrets": true,
        })
    );
    assert_eq!(
        serde_json::to_value(CommandBody::SetHubLink {
            backup: false,
            secrets: true,
        })
        .unwrap(),
        json!({ "type": "set_hub_link", "backup": false, "secrets": true })
    );
    let linked = CommandResult::HubLink {
        is_hub: false,
        hub: Some(LinkedHub {
            address: "hub.lan:7447".into(),
            fingerprint: "ab".into(),
            backup: false,
            secrets: true,
            cliproxyapi: None,
        }),
        volume: None,
        local_hub: false,
    };
    assert_eq!(
        serde_json::to_value(&linked).unwrap(),
        json!({
            "type": "hub_link",
            "is_hub": false,
            "hub": {
                "address": "hub.lan:7447",
                "fingerprint": "ab",
                "backup": false,
                "secrets": true,
            },
        })
    );
    let unlinked = CommandResult::HubLink {
        is_hub: false,
        hub: None,
        volume: None,
        local_hub: false,
    };
    assert_eq!(
        serde_json::to_value(&unlinked).unwrap(),
        json!({ "type": "hub_link", "is_hub": false })
    );
    // A hub installed on the machine but not linked yet, for the client to offer pairing it.
    let installed = CommandResult::HubLink {
        is_hub: false,
        hub: None,
        volume: None,
        local_hub: true,
    };
    let json = json!({ "type": "hub_link", "is_hub": false, "local_hub": true });
    assert_eq!(serde_json::to_value(&installed).unwrap(), json);
    assert_eq!(
        serde_json::from_value::<CommandResult>(json).unwrap(),
        installed
    );
}

#[test]
fn turn_usage_has_its_wire_form_and_may_be_absent() {
    let completed = EventBody::TurnCompleted {
        turn_id: TurnId::new("t1"),
        usage: Some(TurnUsage {
            input: 10,
            output: 20,
            cache_read: 30,
            cache_write: 40,
            cost_usd: Some(0.5),
            cost_estimated: true,
        }),
    };
    let wire = json!({
        "type": "turn_completed",
        "turn_id": "t1",
        "usage": {
            "input": 10,
            "output": 20,
            "cache_read": 30,
            "cache_write": 40,
            "cost_usd": 0.5,
            "cost_estimated": true,
        },
    });
    assert_eq!(serde_json::to_value(&completed).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<EventBody>(wire).unwrap(),
        completed
    );

    // A turn completed before turn usage existed, or whose provider reported none.
    let bare = json!({ "type": "turn_completed", "turn_id": "t1" });
    let decoded = serde_json::from_value::<EventBody>(bare.clone()).unwrap();
    assert_eq!(
        decoded,
        EventBody::TurnCompleted {
            turn_id: TurnId::new("t1"),
            usage: None,
        }
    );
    assert_eq!(serde_json::to_value(&decoded).unwrap(), bare);

    // An unknown cost is left out.
    let unpriced = TurnUsage {
        input: 1,
        ..TurnUsage::default()
    };
    assert_eq!(
        serde_json::to_value(&unpriced).unwrap(),
        json!({ "input": 1, "output": 0, "cache_read": 0, "cache_write": 0, "cost_estimated": false })
    );
}

#[test]
fn usage_summary_has_its_wire_form() {
    for (period, name) in [
        (UsagePeriod::Day, "24h"),
        (UsagePeriod::Week, "7d"),
        (UsagePeriod::ThirtyDays, "30d"),
        (UsagePeriod::Month, "month"),
    ] {
        let wire = json!({ "type": "get_usage_summary", "period": name });
        assert_eq!(
            serde_json::to_value(CommandBody::GetUsageSummary { period }).unwrap(),
            wire
        );
        assert_eq!(
            serde_json::from_value::<CommandBody>(wire).unwrap(),
            CommandBody::GetUsageSummary { period }
        );
    }
    let summary = CommandResult::UsageSummary {
        period: UsagePeriod::Week,
        since: "2026-09-27T12:00:00Z".parse().unwrap(),
        totals: vec![UsageTotal {
            account_id: AccountId::new("work"),
            provider: Provider::Claude,
            model: "opus".into(),
            turns: 2,
            input: 1,
            output: 2,
            cache_read: 3,
            cache_write: 4,
            cost_usd: 1.25,
            cost_estimated: false,
        }],
        failovers: vec![FailoverTotal {
            account_id: AccountId::new("work"),
            limit_hits: 3,
            failovers_out: 1,
            failovers_in: 2,
        }],
    };
    let wire = json!({
        "type": "usage_summary",
        "period": "7d",
        "since": "2026-09-27T12:00:00Z",
        "totals": [{
            "account_id": "work",
            "provider": "claude",
            "model": "opus",
            "turns": 2,
            "input": 1,
            "output": 2,
            "cache_read": 3,
            "cache_write": 4,
            "cost_usd": 1.25,
            "cost_estimated": false,
        }],
        "failovers": [{
            "account_id": "work",
            "limit_hits": 3,
            "failovers_out": 1,
            "failovers_in": 2,
        }],
    });
    assert_eq!(serde_json::to_value(&summary).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<CommandResult>(wire.clone()).unwrap(),
        summary
    );
    // A daemon from before failover counts sends none.
    let mut older = wire;
    older.as_object_mut().unwrap().remove("failovers");
    let CommandResult::UsageSummary { failovers, .. } =
        serde_json::from_value::<CommandResult>(older).unwrap()
    else {
        panic!("expected a usage summary");
    };
    assert_eq!(failovers, []);
}

#[test]
fn usage_periods_start_where_they_say() {
    let now: Timestamp = "2026-10-04T15:30:00Z".parse().unwrap();
    let start = |period: UsagePeriod| period.start(now).to_string();
    assert_eq!(start(UsagePeriod::Day), "2026-10-03T15:30:00Z");
    assert_eq!(start(UsagePeriod::Week), "2026-09-27T15:30:00Z");
    assert_eq!(start(UsagePeriod::ThirtyDays), "2026-09-04T15:30:00Z");
    assert_eq!(start(UsagePeriod::Month), "2026-10-01T00:00:00Z");
    // The month is UTC's: just after midnight UTC on the first, it has only begun.
    let first: Timestamp = "2026-11-01T00:00:01Z".parse().unwrap();
    assert_eq!(
        UsagePeriod::Month.start(first).to_string(),
        "2026-11-01T00:00:00Z"
    );
}

#[test]
fn an_ownership_claim_has_its_wire_form() {
    // Pairing a device by code is gone from the protocol.
    assert!(serde_json::from_value::<CommandBody>(json!({ "type": "pair_device" })).is_err());
    let claim = CommandResult::OwnershipClaim {
        code: "K7Q-4PD".into(),
        fingerprint: "ab".into(),
        addresses: vec!["192.168.1.20:7447".into()],
        expires_at: "2026-10-03T12:10:00Z".parse().unwrap(),
    };
    let wire = json!({
        "type": "ownership_claim",
        "code": "K7Q-4PD",
        "fingerprint": "ab",
        "addresses": ["192.168.1.20:7447"],
        "expires_at": "2026-10-03T12:10:00Z",
    });
    assert_eq!(serde_json::to_value(&claim).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<CommandResult>(wire).unwrap(),
        claim
    );
}

#[test]
fn titles_are_trimmed_single_lines_of_bounded_length() {
    assert_eq!(
        clean_title("  Fix the auth tests \n"),
        Some("Fix the auth tests")
    );
    assert_eq!(clean_title("Ünïcode ✓"), Some("Ünïcode ✓"));
    let longest = "é".repeat(MAX_TITLE_CHARS);
    assert_eq!(clean_title(&longest), Some(longest.as_str()));
    for invalid in [
        String::new(),
        " \t ".into(),
        "two\nlines".into(),
        "tab\tinside".into(),
        "é".repeat(MAX_TITLE_CHARS + 1),
    ] {
        assert_eq!(clean_title(&invalid), None, "{invalid:?}");
    }
}

#[test]
fn unknown_is_never_sent() {
    assert!(serde_json::to_string(&ServerMessage::Unknown).is_err());
    assert!(serde_json::to_string(&EventBody::Unknown).is_err());
    assert!(serde_json::to_string(&ItemBody::Unknown).is_err());
    assert!(serde_json::to_string(&SessionStatus::Unknown).is_err());
}

#[test]
fn unknown_provider_keeps_its_name() {
    let provider: Provider = serde_json::from_value(json!("aider")).unwrap();
    assert_eq!(provider, Provider::Other("aider".into()));
    assert_eq!(serde_json::to_value(&provider).unwrap(), "aider");
    let provider: Provider = serde_json::from_value(json!("claude")).unwrap();
    assert_eq!(provider, Provider::Claude);
}

#[test]
fn invalid_base64_is_rejected() {
    let result: Result<Bytes, _> = serde_json::from_value(json!("not base64!"));
    assert!(result.is_err());
}

#[test]
fn add_account_may_omit_label_and_config_dir() {
    let body: CommandBody = serde_json::from_value(json!({
        "type": "add_account",
        "account_id": "codex-2",
        "provider": "codex",
        "cols": 80,
        "rows": 24
    }))
    .unwrap();
    assert_eq!(
        body,
        CommandBody::AddAccount {
            account_id: AccountId::new("codex-2"),
            provider: Provider::Codex,
            label: None,
            config_dir: None,
            cols: 80,
            rows: 24,
        }
    );
}

#[test]
fn prompts_without_images_keep_their_wire_shape() {
    let prompt = json!({ "type": "send_prompt", "session_id": "s", "text": "hi" });
    let body: CommandBody = serde_json::from_value(prompt.clone()).unwrap();
    assert_eq!(
        body,
        CommandBody::SendPrompt {
            session_id: SessionId::new("s"),
            text: "hi".into(),
            images: Vec::new(),
            files: Vec::new(),
        }
    );
    assert_eq!(serde_json::to_value(&body).unwrap(), prompt);

    let message = json!({ "type": "user_message", "text": "hi" });
    let body: ItemBody = serde_json::from_value(message.clone()).unwrap();
    assert_eq!(
        body,
        ItemBody::UserMessage {
            text: "hi".into(),
            attachments: Vec::new(),
        }
    );
    assert_eq!(serde_json::to_value(&body).unwrap(), message);

    let image = Image {
        media_type: "image/png".into(),
        data: Bytes(b"\x89PNG".to_vec()),
    };
    assert_eq!(
        serde_json::to_value(&image).unwrap(),
        json!({ "media_type": "image/png", "data": "iVBORw==" })
    );
}

#[test]
fn file_attachments_carry_their_name_and_images_none() {
    let image = json!({ "attachment_id": "a1", "media_type": "image/png", "size": 8 });
    let decoded: Attachment = serde_json::from_value(image.clone()).unwrap();
    assert_eq!(decoded.name, None);
    assert_eq!(serde_json::to_value(&decoded).unwrap(), image);

    let file = json!({
        "attachment_id": "a2",
        "media_type": "application/octet-stream",
        "size": 2048,
        "name": "spec.pdf",
    });
    let decoded: Attachment = serde_json::from_value(file.clone()).unwrap();
    assert_eq!(decoded.name.as_deref(), Some("spec.pdf"));
    assert_eq!(serde_json::to_value(&decoded).unwrap(), file);

    let prompt = json!({
        "type": "send_prompt",
        "session_id": "s",
        "text": "read it",
        "files": [{ "name": "a.csv", "data": "YSxi" }],
    });
    let body: CommandBody = serde_json::from_value(prompt.clone()).unwrap();
    assert_eq!(
        body,
        CommandBody::SendPrompt {
            session_id: SessionId::new("s"),
            text: "read it".into(),
            images: Vec::new(),
            files: vec![PromptFile {
                name: "a.csv".into(),
                data: Bytes(b"a,b".to_vec()),
            }],
        }
    );
    assert_eq!(serde_json::to_value(&body).unwrap(), prompt);
}

/// A prompt carrying as many attachment bytes as one may still has a megabyte for its text.
#[test]
fn a_prompt_with_every_attachment_byte_fits_in_a_message() {
    let prompt = ClientMessage::Command(Command {
        id: CommandId::new("c1"),
        body: CommandBody::SendPrompt {
            session_id: SessionId::new("s"),
            text: String::new(),
            images: Vec::new(),
            files: vec![PromptFile {
                name: "a.bin".into(),
                data: Bytes(vec![0; MAX_PROMPT_ATTACHMENT_BYTES]),
            }],
        },
        trace: None,
    });
    let encoded = serde_json::to_vec(&prompt).unwrap().len();
    assert!(encoded + 1024 * 1024 < MAX_MESSAGE_BYTES, "{encoded}");
}

#[test]
fn terminal_purpose_is_tagged() {
    let terminal = Terminal {
        terminal_id: TerminalId::new("t"),
        purpose: TerminalPurpose::Login {
            account_id: AccountId::new("a"),
        },
    };
    assert_eq!(
        serde_json::to_value(&terminal).unwrap(),
        json!({"terminal_id": "t", "purpose": {"type": "login", "account_id": "a"}})
    );
}

fn summary(status: SessionStatus, prs: Vec<PullRequest>) -> SessionSummary {
    SessionSummary {
        session_id: SessionId::new("01J9SESSION"),
        project_id: ProjectId::new("github.com/herder-sh/herder"),
        repo: "/home/dev/herder".into(),
        branch: Some("herder/1a2b3c4d".into()),
        status,
        prs,
        parent: None,
        parent_host: None,
        task: None,
        title: None,
        summary: None,
        head_seq: 17,
        updated_at: at(),
        chat: false,
        origin: None,
        personal_agent: None,
        schedule_run: None,
    }
}

/// One message per variant of every host-sent replication type, and every value of its enums.
fn secret_info() -> SecretInfo {
    SecretInfo {
        set: "prod".into(),
        name: "STRIPE_KEY".into(),
        description: "Stripe API key for the prod account".into(),
        updated_at: at(),
    }
}

fn host_fixtures() -> Vec<HostMessage> {
    let mut messages = vec![
        HostMessage::PublishArtifact {
            request_id: 21,
            version: ArtifactVersion {
                artifact_id: ArtifactId::new("report"),
                version_id: ArtifactVersionId::new("v2"),
                base_version_id: Some(ArtifactVersionId::new("v1")),
            },
            title: "Report".into(),
            file: AttachmentData {
                session_id: SessionId::new("01J9SESSION"),
                attachment: Attachment {
                    attachment_id: AttachmentId::new("report-file"),
                    media_type: FILE_MEDIA_TYPE.into(),
                    name: Some("report.html".into()),
                    size: 3,
                },
                data: Bytes(b"abc".to_vec()),
            },
            edit: None,
        },
        HostMessage::PublishArtifact {
            request_id: 27,
            version: ArtifactVersion {
                artifact_id: ArtifactId::new("report"),
                version_id: ArtifactVersionId::new("v3"),
                base_version_id: Some(ArtifactVersionId::new("v2")),
            },
            title: "Report".into(),
            file: AttachmentData {
                session_id: SessionId::new("01J9EDITING"),
                attachment: Attachment {
                    attachment_id: AttachmentId::new("report-edit"),
                    media_type: FILE_MEDIA_TYPE.into(),
                    name: Some("report.html".into()),
                    size: 3,
                },
                data: Bytes(b"abd".to_vec()),
            },
            edit: Some(ArtifactEditId::new("01J9EDIT")),
        },
        HostMessage::ArtifactEditors {
            people: vec![person_id()],
        },
        HostMessage::ArtifactEditors { people: Vec::new() },
        HostMessage::SignInChallenge {
            request_id: 7,
            challenge: PasskeyChallenge {
                rp_id: PASSKEY_RP_ID.into(),
                challenge: "aG9zdA".into(),
                expires_at: "2026-10-03T12:01:00Z".parse().unwrap(),
                allow_credentials: Vec::new(),
            },
        },
        HostMessage::ArtifactEditStatus {
            edit_id: ArtifactEditId::new("01J9EDIT"),
            status: ArtifactEditStatus::Started {
                session_id: SessionId::new("01J9EDITING"),
            },
        },
        HostMessage::ArtifactEditStatus {
            edit_id: ArtifactEditId::new("01J9EDIT"),
            status: ArtifactEditStatus::Finished {
                reply: Some("Made the header sticky.".into()),
            },
        },
        HostMessage::ArtifactEditStatus {
            edit_id: ArtifactEditId::new("01J9EDIT"),
            status: ArtifactEditStatus::Finished { reply: None },
        },
        HostMessage::ArtifactEditStatus {
            edit_id: ArtifactEditId::new("01J9EDIT"),
            status: ArtifactEditStatus::Failed {
                message: "no account can run this edit".into(),
            },
        },
        HostMessage::ListSecrets { request_id: 7 },
        HostMessage::FetchSecrets(SecretFetch {
            request_id: 8,
            session_id: SessionId::new("01J9SESSION"),
            secrets: vec![
                "STRIPE_KEY".parse().unwrap(),
                "prod/DB_URL".parse().unwrap(),
            ],
        }),
        HostMessage::FetchHostSecrets(HostSecretFetch {
            request_id: 9,
            purpose: "bot:trip1-team".into(),
            secrets: vec!["SLACK_BOT_TOKEN".parse().unwrap()],
        }),
        HostMessage::Hello(HostHello {
            backup_only: false,
            addresses: Vec::new(),
            fingerprint: None,
            replication_version: REPLICATION_VERSION,
            host_id: HostId::new("01J9HOST"),
            host_name: "devbox".into(),
            build: "herder/0.0.0".into(),
            pairing_code: Some("483-921".into()),
            attachments_cap: Some(1 << 30),
            relay: true,
            cloudflare_relay: true,
            wireguard_key: Some("xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=".into()),
        }),
        HostMessage::Hello(HostHello {
            backup_only: false,
            addresses: Vec::new(),
            fingerprint: None,
            replication_version: REPLICATION_VERSION,
            host_id: HostId::new("01J9HOST"),
            host_name: "devbox".into(),
            build: "herder/0.0.0".into(),
            pairing_code: None,
            attachments_cap: None,
            relay: false,
            cloudflare_relay: false,
            wireguard_key: None,
        }),
        HostMessage::Session(SessionSummary {
            parent: Some(SessionId::new("01J9PRIMARY")),
            task: Some("write the tests".into()),
            title: Some("Write the tests".into()),
            ..summary(SessionStatus::Running, Vec::new())
        }),
        HostMessage::Session(SessionSummary {
            origin: Some(SessionOrigin {
                bot_id: BotId::new("trash-can"),
                kind: BotKind::Slack,
                by: "Ada".into(),
                place: BotPlace::Direct,
            }),
            ..summary(SessionStatus::Running, Vec::new())
        }),
        HostMessage::Session(SessionSummary {
            origin: Some(SessionOrigin {
                bot_id: BotId::new("trash-can"),
                kind: BotKind::Telegram,
                by: "Ada".into(),
                place: BotPlace::Channel {
                    name: "Team".into(),
                },
            }),
            ..summary(SessionStatus::Running, Vec::new())
        }),
    ];
    let statuses = [
        SessionStatus::Idle,
        SessionStatus::WaitingForCapacity,
        SessionStatus::NeedsYou,
        SessionStatus::NeedsLogin,
        SessionStatus::Error,
        SessionStatus::Archived,
        SessionStatus::Moved,
    ];
    messages.extend(
        statuses
            .into_iter()
            .map(|status| HostMessage::Session(summary(status, Vec::new()))),
    );
    let prs = vec![
        pr(
            PrState::Draft,
            CiStatus::None,
            ReviewStatus::None,
            Mergeable::Unknown,
        ),
        pr(
            PrState::Open,
            CiStatus::Pending,
            ReviewStatus::Required,
            Mergeable::Clean,
        ),
        pr(
            PrState::Merged,
            CiStatus::Passing,
            ReviewStatus::Approved,
            Mergeable::Conflicting,
        ),
        pr(
            PrState::Closed,
            CiStatus::Failing,
            ReviewStatus::ChangesRequested,
            Mergeable::Clean,
        ),
    ];
    messages.push(HostMessage::Session(summary(SessionStatus::Idle, prs)));
    let record = |seq, by: Option<&str>, body: Value| JournalRecord {
        seq,
        at: at(),
        by: by.map(UserId::new),
        body: RawEventBody::from_value(body).unwrap(),
    };
    messages.push(HostMessage::Batch(Batch {
        session_id: SessionId::new("01J9SESSION"),
        events: vec![
            record(
                3,
                Some("01J9OWNER"),
                json!({ "type": "turn_started", "turn_id": "01J9TURN" }),
            ),
            record(
                4,
                None,
                json!({ "type": "event_from_the_future", "detail": { "n": 1 } }),
            ),
        ],
    }));
    messages.push(HostMessage::Attachment(AttachmentData {
        session_id: SessionId::new("01J9SESSION"),
        attachment: Attachment {
            attachment_id: AttachmentId::new("01J9IMAGE"),
            media_type: "image/png".into(),
            size: 8,
            name: None,
        },
        data: Bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
    }));
    messages.push(HostMessage::Attachment(AttachmentData {
        session_id: SessionId::new("01J9SESSION"),
        attachment: Attachment {
            attachment_id: AttachmentId::new("01J9FILE"),
            media_type: FILE_MEDIA_TYPE.into(),
            size: 5,
            name: Some("notes.txt".into()),
        },
        data: Bytes(b"notes".to_vec()),
    }));
    messages.extend(child_traffic().into_iter().map(ChildTraffic::into_host));
    messages.extend(schedules::host());
    messages.extend(hub_sessions::host());
    messages.extend(bot_agents::host());
    messages.extend(personal_agent::host());
    messages.extend(placement::host());
    messages
}

/// One message per variant of every hub-sent replication type, and every value of its enums.
fn hub_fixtures() -> Vec<HubMessage> {
    let cursor = |after_seq| Cursor {
        session_id: SessionId::new("01J9SESSION"),
        after_seq,
    };
    let mut messages = vec![
        HubMessage::EditArtifact(ArtifactEdit {
            edit_id: ArtifactEditId::new("01J9EDIT"),
            person_id: person_id(),
            artifact_id: ArtifactId::new("report"),
            base_version_id: ArtifactVersionId::new("v2"),
            title: "Report".into(),
            file: PromptFile {
                name: "report.html".into(),
                data: Bytes(b"abc".to_vec()),
            },
            versions: vec![
                ArtifactEditVersion {
                    version_id: ArtifactVersionId::new("v2"),
                    title: "Report".into(),
                    published_at: at(),
                    request: Some("Use a darker header".into()),
                },
                ArtifactEditVersion {
                    version_id: ArtifactVersionId::new("v1"),
                    title: "Report draft".into(),
                    published_at: at(),
                    request: None,
                },
            ],
            request: "Make the header sticky".into(),
        }),
        HubMessage::ArtifactPublished {
            request_id: 21,
            url: "https://hub.example.com/a/report".into(),
        },
        HubMessage::ArtifactPublishRefused {
            request_id: 22,
            reason: ArtifactPublishRefusal::Disabled,
        },
        HubMessage::ArtifactPublishRefused {
            request_id: 23,
            reason: ArtifactPublishRefusal::Forbidden,
        },
        HubMessage::ArtifactPublishRefused {
            request_id: 24,
            reason: ArtifactPublishRefusal::Invalid,
        },
        HubMessage::ArtifactPublishRefused {
            request_id: 25,
            reason: ArtifactPublishRefusal::Conflict,
        },
        HubMessage::ArtifactPublishRefused {
            request_id: 26,
            reason: ArtifactPublishRefusal::Unavailable,
        },
        HubMessage::Hello(HubHello {
            summary_hashes: Default::default(),
            artifact_publication: true,
            replication_version: REPLICATION_VERSION,
            build: "herder/0.0.0".into(),
            acked: vec![cursor(12)],
            cliproxyapi: Some("https://cpa.lan:8317".into()),
            cliproxyapi_relay: false,
            relay_grant: None,
            wireguard: Some(WireGuardEnrollment {
                endpoint: "hub.example.com:51820".into(),
                hub_public_key: "HIgo9xNzJMWLKASShiTqIybxZ0U3wGLiUeJ1PKf8ykw=".into(),
                address: "10.247.0.3".into(),
                hub_address: "10.247.0.1:7447".into(),
            }),
        }),
        HubMessage::Hello(HubHello {
            summary_hashes: Default::default(),
            artifact_publication: false,
            replication_version: REPLICATION_VERSION,
            build: "herder/0.0.0".into(),
            acked: Vec::new(),
            cliproxyapi: None,
            cliproxyapi_relay: true,
            relay_grant: Some(relay_grant()),
            wireguard: None,
        }),
        HubMessage::RelayGrant {
            grant: Some(relay_grant()),
        },
        HubMessage::RelayGrant { grant: None },
        HubMessage::RelayOpen {
            stream_id: "01J9STREAM".into(),
            device_id: DeviceId::new("01J9DEVICE"),
        },
        HubMessage::SignInChallenge {
            request_id: 7,
            device: "cd".repeat(32),
        },
        HubMessage::Ack(cursor(17)),
        HubMessage::Rejected {
            cursor: cursor(12),
            reason: RejectReason::Gap,
        },
        HubMessage::Rejected {
            cursor: cursor(12),
            reason: RejectReason::Conflict,
        },
    ];
    messages.push(HubMessage::SecretList {
        request_id: 7,
        secrets: vec![secret_info()],
    });
    messages.push(HubMessage::SecretValues {
        request_id: 8,
        secrets: vec![FetchedSecret {
            secret: "STRIPE_KEY".parse().unwrap(),
            set: "prod".into(),
            value: SecretValue::new("sk_test_123").unwrap(),
        }],
    });
    let states = [
        ProviderLoginState::Active,
        ProviderLoginState::CoolingDown,
        ProviderLoginState::NeedsSignIn,
        ProviderLoginState::Error,
        ProviderLoginState::Disabled,
    ];
    messages.push(HubMessage::ProviderLogins {
        logins: states
            .into_iter()
            .map(|state| ProviderLogin {
                name: "claude-ada@example.com.json".into(),
                provider: Provider::Claude,
                label: Some("Work".into()),
                email: Some("ada@example.com".into()),
                fallback: true,
                usage: vec![UsageWindow {
                    window: "seven_day".into(),
                    used_percent: 12.5,
                    resets_at: Some(at()),
                }],
                pin: "claude-ada-example-com".into(),
                state,
                until: (state == ProviderLoginState::CoolingDown).then(at),
                message: None,
            })
            .collect(),
    });
    for code in [
        SecretErrorCode::Ambiguous,
        SecretErrorCode::Unknown,
        SecretErrorCode::NotGranted,
        SecretErrorCode::NoHub,
        SecretErrorCode::HubUnreachable,
    ] {
        messages.push(HubMessage::SecretsRefused {
            request_id: 8,
            error: SecretError {
                code,
                message: "no".into(),
                secret: Some("DB_URL".parse().unwrap()),
                candidates: vec![
                    "prod/DB_URL".parse().unwrap(),
                    "staging/DB_URL".parse().unwrap(),
                ],
            },
        });
    }
    let codes = [
        ReplicationErrorCode::BadRequest,
        ReplicationErrorCode::Forbidden,
        ReplicationErrorCode::Internal,
    ];
    messages.extend(codes.into_iter().map(|code| HubMessage::Error {
        error: ReplicationError {
            code,
            message: "detail".into(),
        },
    }));
    messages.extend(child_traffic().into_iter().map(ChildTraffic::into_hub));
    messages.extend(schedules::hub());
    messages.extend(hub_sessions::hub());
    messages.extend(bot_agents::hub());
    // The hub's index lists sessions as hosts summarize them, with every value of theirs.
    let sessions = host_fixtures()
        .into_iter()
        .filter_map(|message| match message {
            HostMessage::Session(summary) => Some(summary),
            _ => None,
        })
        .collect();
    messages.push(HubMessage::HubSessions(HubSessions {
        request_id: 5,
        outcome: HubSessionsOutcome::Listed {
            machines: vec![HubMachine {
                host_id: HostId::new("01J9LINUX"),
                name: "Box".into(),
                online: false,
                sessions,
            }],
        },
    }));
    messages.extend(personal_agent::hub());
    messages.extend(placement::hub());
    messages
}

/// A message the hub carries between a primary's host and its child's host, in the same
/// shape each way.
#[derive(Clone)]
enum ChildTraffic {
    Spawn(ChildSpawn),
    SpawnResult(ChildSpawnResult),
    Command(ChildCommand),
    CommandResult(ChildCommandResult),
    Update(ChildUpdate),
    UpdateAck(Cursor),
}

impl ChildTraffic {
    fn into_host(self) -> HostMessage {
        match self {
            Self::Spawn(m) => HostMessage::SpawnChild(m),
            Self::SpawnResult(m) => HostMessage::ChildSpawnResult(m),
            Self::Command(m) => HostMessage::ChildCommand(m),
            Self::CommandResult(m) => HostMessage::ChildCommandResult(m),
            Self::Update(m) => HostMessage::ChildUpdate(m),
            Self::UpdateAck(m) => HostMessage::ChildUpdateAck(m),
        }
    }

    fn into_hub(self) -> HubMessage {
        match self {
            Self::Spawn(m) => HubMessage::SpawnChild(m),
            Self::SpawnResult(m) => HubMessage::ChildSpawnResult(m),
            Self::Command(m) => HubMessage::ChildCommand(m),
            Self::CommandResult(m) => HubMessage::ChildCommandResult(m),
            Self::Update(m) => HubMessage::ChildUpdate(m),
            Self::UpdateAck(m) => HubMessage::ChildUpdateAck(m),
        }
    }
}

fn child_spawn() -> ChildSpawn {
    ChildSpawn {
        child_session_id: SessionId::new("01J9CHILD"),
        parent_session_id: SessionId::new("01J9PRIMARY"),
        parent_host: HostId::new("01J9LINUX"),
        project_id: ProjectId::new("github.com/herder-sh/herder"),
        checkpoint: "4b825dc642cb6eb9a060e54bf8d69288fbee4904".into(),
        task: "Build the Mac app".into(),
        prompt: "Build and test the Apple apps".into(),
        provider: Provider::Claude,
        model: Some("opus".into()),
        permission_ceiling: PermissionMode::AutoEdit,
        hop_count: 1,
        needs: vec![Need::Macos, Need::Linux, Need::Xcode],
    }
}

/// Every variant of the children-on-other-machines traffic and its enums.
fn child_traffic() -> Vec<ChildTraffic> {
    let child = || SessionId::new("01J9CHILD");
    let primary = || SessionId::new("01J9PRIMARY");
    let question = || ChildRequestRef::Question {
        question_id: QuestionId::new("01J9QUESTION"),
    };
    let approval = || ChildRequestRef::Approval {
        approval_id: ApprovalId::new("01J9APPROVAL"),
    };
    let mut traffic = vec![
        ChildTraffic::Spawn(child_spawn()),
        ChildTraffic::SpawnResult(ChildSpawnResult {
            child_session_id: child(),
            parent_session_id: primary(),
            outcome: ChildSpawnOutcome::Created {
                host_id: HostId::new("01J9MAC"),
                branch: Some("herder/01J9CHILD".into()),
            },
        }),
        ChildTraffic::UpdateAck(Cursor {
            session_id: child(),
            after_seq: 12,
        }),
    ];
    let refusals = [
        ChildRefusal::NotAllowed,
        ChildRefusal::HostBusy {
            retry_after_secs: 30,
        },
        ChildRefusal::NotFound,
        ChildRefusal::AlreadyResolved,
    ];
    for reason in refusals {
        traffic.push(ChildTraffic::SpawnResult(ChildSpawnResult {
            child_session_id: child(),
            parent_session_id: primary(),
            outcome: ChildSpawnOutcome::Refused {
                reason,
                message: "no".into(),
            },
        }));
        traffic.push(ChildTraffic::CommandResult(ChildCommandResult {
            request_id: 3,
            child_session_id: child(),
            outcome: ChildCommandOutcome::Refused {
                reason,
                message: "no".into(),
            },
        }));
    }
    traffic.push(ChildTraffic::CommandResult(ChildCommandResult {
        request_id: 4,
        child_session_id: child(),
        outcome: ChildCommandOutcome::Done { queued: true },
    }));
    let commands = [
        ChildCommandBody::Send {
            text: "Also run the iOS tests".into(),
            hop_count: 1,
            permission_ceiling: PermissionMode::AutoEdit,
        },
        ChildCommandBody::AnswerQuestion {
            question_id: QuestionId::new("01J9QUESTION"),
            answer: Answer::Text { text: "yes".into() },
        },
        ChildCommandBody::DecideApproval {
            approval_id: ApprovalId::new("01J9APPROVAL"),
            decision: ApprovalDecision::Allow,
        },
        ChildCommandBody::AnswerQuestion {
            question_id: QuestionId::new("01J9QUESTION"),
            answer: Answer::Choice { index: 0 },
        },
        ChildCommandBody::AnswerQuestion {
            question_id: QuestionId::new("01J9QUESTION"),
            answer: Answer::Choices {
                indices: vec![0, 1],
            },
        },
        ChildCommandBody::DecideApproval {
            approval_id: ApprovalId::new("01J9APPROVAL"),
            decision: ApprovalDecision::Deny,
        },
        ChildCommandBody::Escalate {
            request: question(),
            note: Some("Your call".into()),
        },
        ChildCommandBody::Escalate {
            request: approval(),
            note: None,
        },
    ];
    let ceilings = [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::FullAccess,
    ];
    let commands = commands
        .into_iter()
        .chain(ceilings.map(|permission_ceiling| ChildCommandBody::Send {
            text: "Go on".into(),
            hop_count: 2,
            permission_ceiling,
        }));
    traffic.extend(commands.enumerate().map(|(i, body)| {
        ChildTraffic::Command(ChildCommand {
            request_id: i as u64,
            child_session_id: child(),
            parent_session_id: primary(),
            body,
        })
    }));
    let updates = [
        ChildUpdateBody::Reported {
            turn_id: TurnId::new("01J9TURN"),
            summary: "Built and tested".into(),
            status: SessionStatus::Idle,
        },
        ChildUpdateBody::Status {
            status: SessionStatus::Running,
        },
        ChildUpdateBody::Requested {
            request: ChildRequest::Question {
                question_id: QuestionId::new("01J9QUESTION"),
                text: "Sign the build?".into(),
                choices: vec!["Yes".into(), "No".into()],
                multi_select: true,
            },
        },
        ChildUpdateBody::Requested {
            request: ChildRequest::Approval {
                approval_id: ApprovalId::new("01J9APPROVAL"),
                summary: "Run xcodebuild".into(),
            },
        },
        ChildUpdateBody::Withdrawn {
            request: question(),
        },
        ChildUpdateBody::Withdrawn {
            request: approval(),
        },
    ];
    let statuses = [
        SessionStatus::WaitingForCapacity,
        SessionStatus::NeedsYou,
        SessionStatus::NeedsLogin,
        SessionStatus::Error,
        SessionStatus::Archived,
        SessionStatus::Moved,
    ];
    let updates = updates
        .into_iter()
        .chain(statuses.map(|status| ChildUpdateBody::Status { status }));
    traffic.extend(updates.enumerate().map(|(i, body)| {
        ChildTraffic::Update(ChildUpdate {
            child_session_id: child(),
            parent_session_id: primary(),
            parent_host: HostId::new("01J9LINUX"),
            seq: i as u64 + 1,
            body,
        })
    }));
    traffic
}

/// The hub forwards child traffic as it got it: the host's message and the hub's of the same
/// name have one wire shape.
#[test]
fn child_traffic_has_one_shape_each_way() {
    for message in child_traffic() {
        let host = serde_json::to_value(message.clone().into_host()).unwrap();
        let hub = serde_json::to_value(message.into_hub()).unwrap();
        assert_eq!(host, hub);
    }
    assert_eq!(
        serde_json::to_value(HostMessage::SpawnChild(child_spawn())).unwrap(),
        json!({
            "type": "spawn_child",
            "child_session_id": "01J9CHILD",
            "parent_session_id": "01J9PRIMARY",
            "parent_host": "01J9LINUX",
            "project_id": "github.com/herder-sh/herder",
            "checkpoint": "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "task": "Build the Mac app",
            "prompt": "Build and test the Apple apps",
            "provider": "claude",
            "model": "opus",
            "permission_ceiling": "auto_edit",
            "hop_count": 1,
            "needs": ["macos", "linux", "xcode"],
        })
    );
    let bare: ChildSpawn = serde_json::from_value(json!({
        "child_session_id": "01J9CHILD",
        "parent_session_id": "01J9PRIMARY",
        "parent_host": "01J9LINUX",
        "project_id": "github.com/herder-sh/herder",
        "checkpoint": "4b825dc6",
        "task": "t",
        "prompt": "p",
        "provider": "codex",
        "permission_ceiling": "read_only",
        "hop_count": 0,
    }))
    .unwrap();
    assert_eq!((bare.model, bare.needs), (None, Vec::new()));
}

#[test]
fn every_replication_message_round_trips() {
    host_fixtures().iter().for_each(assert_round_trips);
    hub_fixtures().iter().for_each(assert_round_trips);
}

#[test]
fn every_replication_message_matches_its_schema() {
    assert_valid(&host_schema(), &host_fixtures());
    assert_valid(&hub_schema(), &hub_fixtures());
}

#[test]
fn replication_fixtures_cover_every_variant_and_enum_value() {
    assert_covered(&host_schema(), &host_fixtures());
    assert_covered(&hub_schema(), &hub_fixtures());
}

fn relay_error_fixtures() -> Vec<RelayError> {
    [
        RelayErrorCode::BadRequest,
        RelayErrorCode::Forbidden,
        RelayErrorCode::UnknownHost,
        RelayErrorCode::HostOffline,
        RelayErrorCode::Busy,
        RelayErrorCode::Internal,
        RelayErrorCode::Unreachable,
    ]
    .into_iter()
    .map(|code| RelayError {
        code,
        message: "detail".into(),
    })
    .collect()
}

#[test]
fn a_relay_refusal_round_trips_matches_its_schema_and_has_an_error_status() {
    let refusals = relay_error_fixtures();
    refusals.iter().for_each(assert_round_trips);
    assert_valid(&relay_error_schema(), &refusals);
    assert_covered(&relay_error_schema(), &refusals);
    for refusal in &refusals {
        assert!((400..600).contains(&refusal.code.status()), "{refusal:?}");
    }
    assert_eq!(RelayErrorCode::HostOffline.status(), 503);
    assert_eq!(RelayErrorCode::UnknownHost.status(), 404);
}

#[test]
fn a_relay_route_is_named_by_its_path() {
    let routes = [
        (
            RelayRoute::Machine(HostId::new("01J9HOST")),
            "/machines/01J9HOST",
        ),
        (
            RelayRoute::Stream("01J9STREAM".into()),
            "/streams/01J9STREAM",
        ),
        (RelayRoute::Proxy, "/proxy"),
        // Any id makes one segment.
        (
            RelayRoute::Machine(HostId::new("a/b c%")),
            "/machines/a%2Fb%20c%25",
        ),
        (RelayRoute::Stream("ü".into()), "/streams/%C3%BC"),
        (
            RelayRoute::Gateway("wg://home/192.168.1.5:7447".into()),
            "/gateway/wg%3A%2F%2Fhome%2F192.168.1.5%3A7447",
        ),
        (
            RelayRoute::Gateway("[fd00::5]:7447".into()),
            "/gateway/%5Bfd00%3A%3A5%5D%3A7447",
        ),
    ];
    for (route, path) in routes {
        assert_eq!(route.path(), path);
        assert_eq!(RelayRoute::parse(path), Some(route.clone()), "{path}");
        assert_eq!(RelayRoute::parse(&format!("{path}?x=1")), Some(route));
    }
    for other in [
        "/",
        "",
        "/machines/",
        "/machines",
        "/machines/a/b",
        "/machines/%zz",
        "/machines/%C3",
        "/streams/",
        "/proxy/",
        "/proxyx",
        "/gateway/",
        "/other",
    ] {
        assert_eq!(RelayRoute::parse(other), None, "{other}");
    }
}

#[test]
fn relay_schemas_match_their_snapshots() {
    assert_schema_snapshot("relay_error.json", &relay_error_schema());
}

#[test]
fn relay_fields_are_absent_unless_set() {
    // Older peers never see a field they do not know.
    let hello = HostHello {
        backup_only: false,
        addresses: Vec::new(),
        fingerprint: None,
        replication_version: REPLICATION_VERSION,
        host_id: HostId::new("01J9HOST"),
        host_name: "devbox".into(),
        build: "herder/0.0.0".into(),
        pairing_code: None,
        attachments_cap: None,
        relay: false,
        cloudflare_relay: false,
        wireguard_key: None,
    };
    assert!(serde_json::to_value(&hello).unwrap().get("relay").is_none());
    assert!(
        serde_json::to_value(&hello)
            .unwrap()
            .get("wireguard_key")
            .is_none()
    );
    assert!(
        serde_json::to_value(&hello)
            .unwrap()
            .get("cloudflare_relay")
            .is_none()
    );
    let old: HostHello = serde_json::from_value(serde_json::to_value(&hello).unwrap()).unwrap();
    assert!(!old.relay);
    let hello = HubHello {
        summary_hashes: Default::default(),
        artifact_publication: false,
        replication_version: REPLICATION_VERSION,
        build: "herder/0.0.0".into(),
        acked: Vec::new(),
        cliproxyapi: None,
        cliproxyapi_relay: false,
        relay_grant: None,
        wireguard: None,
    };
    let value = serde_json::to_value(&hello).unwrap();
    assert!(value.get("artifact_publication").is_none());
    assert!(
        !serde_json::from_value::<HubHello>(value.clone())
            .unwrap()
            .artifact_publication
    );
    assert!(value.get("cliproxyapi_relay").is_none());
    assert!(value.get("relay_grant").is_none());
    assert!(value.get("wireguard").is_none());
}

#[test]
fn host_schema_matches_snapshot() {
    assert_schema_snapshot("host_message.json", &host_schema());
}

#[test]
fn hub_schema_matches_snapshot() {
    assert_schema_snapshot("hub_message.json", &hub_schema());
}

#[test]
fn journal_records_carry_bodies_as_stored() {
    let event = Event {
        session_id: SessionId::new("01J9SESSION"),
        seq: 3,
        at: at(),
        by: Some(UserId::new("01J9OWNER")),
        body: EventBody::ItemAdded {
            item: item(ItemBody::UserMessage {
                text: "hi".into(),
                attachments: Vec::new(),
            }),
        },
    };
    let record = JournalRecord::from_event(&event).unwrap();
    assert_eq!(
        serde_json::to_value(&record).unwrap(),
        json!({
            "seq": 3,
            "at": "2026-10-02T12:00:00Z",
            "by": "01J9OWNER",
            "body": serde_json::to_value(&event.body).unwrap(),
        })
    );
    assert_eq!(record.body.event_type(), "item_added");
    assert_eq!(record.to_event(SessionId::new("01J9SESSION")), event);
    assert!(
        JournalRecord::from_event(&Event {
            body: EventBody::Unknown,
            ..event
        })
        .is_err()
    );
}

#[test]
fn unknown_event_types_pass_through_verbatim() {
    let body = json!({ "type": "event_from_the_future", "detail": { "n": 1 } });
    let raw: RawEventBody = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(raw.event_type(), "event_from_the_future");
    assert_eq!(raw.decode(), EventBody::Unknown);
    assert_eq!(serde_json::to_value(&raw).unwrap(), body);
    // A known type whose shape changed is kept as well, and decodes like the store reads it.
    let changed = json!({ "type": "turn_started", "turn": 7 });
    let raw = RawEventBody::from_value(changed.clone()).unwrap();
    assert_eq!(raw.decode(), EventBody::Unknown);
    assert_eq!(serde_json::to_value(&raw).unwrap(), changed);
}

#[test]
fn event_bodies_without_a_string_type_are_rejected() {
    for body in [
        json!({ "kind": "x" }),
        json!({ "type": 1 }),
        json!("turn_started"),
    ] {
        assert!(serde_json::from_value::<RawEventBody>(body).is_err());
    }
}

#[test]
fn unknown_replication_tags_decode_to_unknown() {
    let host: HostMessage = serde_json::from_value(json!({ "type": "future", "x": 1 })).unwrap();
    assert_eq!(host, HostMessage::Unknown);
    let hub: HubMessage = serde_json::from_value(json!({ "type": "future", "x": 1 })).unwrap();
    assert_eq!(hub, HubMessage::Unknown);
    assert!(serde_json::to_string(&HostMessage::Unknown).is_err());
    assert!(serde_json::to_string(&HubMessage::Unknown).is_err());
}

#[test]
fn replication_optional_fields_may_be_absent() {
    let hello: HostMessage = serde_json::from_value(json!({
        "type": "hello",
        "replication_version": REPLICATION_VERSION,
        "host_id": "01J9HOST",
        "host_name": "devbox",
        "build": "herder/0.0.0"
    }))
    .unwrap();
    let HostMessage::Hello(hello) = hello else {
        panic!("not a hello: {hello:?}")
    };
    assert_eq!(hello.pairing_code, None);
    let session: HostMessage = serde_json::from_value(json!({
        "type": "session",
        "session_id": "01J9SESSION",
        "project_id": "github.com/herder-sh/herder",
        "repo": "/home/dev/herder",
        "branch": "herder/1a2b3c4d",
        "status": "idle",
        "prs": [],
        "head_seq": 1,
        "updated_at": "2026-10-02T12:00:00Z"
    }))
    .unwrap();
    let HostMessage::Session(session) = session else {
        panic!("not a session: {session:?}")
    };
    assert_eq!(
        (session.parent, session.task, session.title),
        (None, None, None)
    );
}

/// The hub never writes to a host's sessions: nothing it can send carries an event or a command.
#[test]
fn hub_messages_carry_no_events_or_commands() {
    let schema = hub_schema();
    let defs = schema.as_value()["$defs"].as_object().unwrap();
    for absent in [
        "Event",
        "EventBody",
        "RawEventBody",
        "JournalRecord",
        "Batch",
        "Command",
    ] {
        assert!(!defs.contains_key(absent), "hub schema has {absent}");
    }
}

#[test]
fn status_retry_deadline_is_optional_and_round_trips() {
    let old = serde_json::json!({"type":"session_status_changed","status":"waiting_for_capacity"});
    let body: EventBody = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(body).unwrap(), old);
    let scheduled = EventBody::SessionStatusChanged {
        status: SessionStatus::WaitingForCapacity,
        retry_at: Some("2026-10-03T21:20:00Z".parse().unwrap()),
    };
    let json = serde_json::to_value(&scheduled).unwrap();
    assert_eq!(json["retry_at"], "2026-10-03T21:20:00Z");
    assert_eq!(
        serde_json::from_value::<EventBody>(json).unwrap(),
        scheduled
    );
}

#[test]
fn transcript_ancestry_is_optional_and_round_trips() {
    let mut nested = item(ItemBody::AssistantMessage {
        text: "Child output".into(),
    });
    let root = serde_json::to_value(&nested).unwrap();
    assert!(root.get("parent_call_id").is_none());
    assert_eq!(
        serde_json::from_value::<Item>(root).unwrap().parent_call_id,
        None
    );
    nested.parent_call_id = Some(ItemId::new("spawning-tool"));
    let json = serde_json::to_value(&nested).unwrap();
    assert_eq!(json["parent_call_id"], "spawning-tool");
    assert_eq!(serde_json::from_value::<Item>(json).unwrap(), nested);
}

#[test]
fn agent_provenance_is_optional_and_round_trips_with_the_item() {
    let mut prompt = item(ItemBody::UserMessage {
        text: "Review this".into(),
        attachments: vec![],
    });
    assert!(
        serde_json::to_value(&prompt)
            .unwrap()
            .get("agent_message")
            .is_none()
    );
    prompt.agent_message = Some(herder_protocol::AgentMessage {
        sender_session_id: SessionId::new("sender"),
        message_id: "review-1".into(),
        hop_count: 2,
        permission_ceiling: PermissionMode::Ask,
    });
    let json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(json["agent_message"]["sender_session_id"], "sender");
    assert_eq!(serde_json::from_value::<Item>(json).unwrap(), prompt);
}

#[test]
fn follow_up_provenance_is_optional_and_round_trips_with_the_item() {
    let mut prompt = item(ItemBody::UserMessage {
        text: "CI failed".into(),
        attachments: vec![],
    });
    assert!(
        serde_json::to_value(&prompt)
            .unwrap()
            .get("follow_up")
            .is_none()
    );
    prompt.follow_up = Some(FollowUp {
        reason: FollowUpReason::CiFailed,
        pr: Some(7),
        head_sha: Some("abc".into()),
    });
    let json = serde_json::to_value(&prompt).unwrap();
    assert_eq!(
        json["follow_up"],
        json!({ "reason": "ci_failed", "pr": 7, "head_sha": "abc" })
    );
    assert_eq!(serde_json::from_value::<Item>(json).unwrap(), prompt);

    let stalled: FollowUp = serde_json::from_value(json!({ "reason": "stalled" })).unwrap();
    assert_eq!((stalled.pr, stalled.head_sha), (None, None));
    let future: FollowUp = serde_json::from_value(json!({ "reason": "deployed" })).unwrap();
    assert_eq!(future.reason, FollowUpReason::Unknown);
}

#[test]
fn an_endpoint_key_is_never_shown_in_debug_output() {
    let command = CommandBody::AddEndpointAccount {
        account_id: AccountId::new("claude-fleet"),
        provider: Provider::Claude,
        label: None,
        endpoint: "http://127.0.0.1:8317".into(),
        key: Some(SecretValue::new("cpa_client_key").unwrap()),
        key_secret: None,
    };
    assert!(!format!("{command:?}").contains("cpa_client_key"));
    let json = serde_json::to_value(&command).unwrap();
    assert_eq!(json["type"], "add_endpoint_account");
    assert_eq!(json["key"], "cpa_client_key");
}

#[test]
fn an_account_without_an_endpoint_logs_in() {
    let account: Account = serde_json::from_value(json!({
        "account_id": "a",
        "provider": "claude",
        "label": "Main",
        "usage": []
    }))
    .unwrap();
    assert_eq!(account.endpoint, None);
    let json = serde_json::to_value(&account).unwrap();
    assert!(json.get("endpoint").is_none());
    let message: ClientMessage = serde_json::from_value(json!({
        "type": "command",
        "id": "c",
        "body": { "type": "set_account_settings", "account_id": "a", "label": "Main" }
    }))
    .unwrap();
    let ClientMessage::Command(Command {
        body: CommandBody::SetAccountSettings { endpoint, key, .. },
        ..
    }) = message
    else {
        panic!("expected set_account_settings");
    };
    assert_eq!((endpoint, key), (None, None));
}

#[test]
fn an_endpoint_key_can_be_a_hub_secret_named_not_held() {
    let command: CommandBody = serde_json::from_value(json!({
        "type": "add_endpoint_account",
        "account_id": "hub",
        "provider": "claude",
        "endpoint": "https://hub.example.com:8317",
        "key_secret": "CLIPROXYAPI_KEY"
    }))
    .unwrap();
    let CommandBody::AddEndpointAccount {
        key, key_secret, ..
    } = &command
    else {
        panic!("expected add_endpoint_account");
    };
    assert_eq!(key, &None);
    assert_eq!(key_secret, &Some("CLIPROXYAPI_KEY".parse().unwrap()));
    let json = serde_json::to_value(&command).unwrap();
    assert!(json.get("key").is_none());
    // A key secret is a secret's name, `NAME` or `set/NAME`, never a value.
    assert!(
        serde_json::from_value::<CommandBody>(json!({
            "type": "add_endpoint_account",
            "account_id": "hub",
            "provider": "claude",
            "endpoint": "https://hub.example.com:8317",
            "key_secret": "sk-not a name"
        }))
        .is_err()
    );
}

#[test]
fn an_account_without_fallback_rotates() {
    let account: Account = serde_json::from_value(json!({
        "account_id": "a",
        "provider": "claude",
        "label": "Main",
        "usage": []
    }))
    .unwrap();
    assert!(!account.fallback);
    let message: ClientMessage = serde_json::from_value(json!({
        "type": "command",
        "id": "c",
        "body": { "type": "set_account_settings", "account_id": "a", "label": "Main" }
    }))
    .unwrap();
    let ClientMessage::Command(Command {
        body: CommandBody::SetAccountSettings { fallback, .. },
        ..
    }) = message
    else {
        panic!("expected set_account_settings");
    };
    assert_eq!(fallback, None);
}

#[test]
fn settings_without_mcp_servers_decode_with_none() {
    let mut json = serde_json::to_value(settings()).unwrap();
    json.as_object_mut().unwrap().remove("mcp_servers");
    let decoded: DaemonSettings = serde_json::from_value(json).unwrap();
    assert!(decoded.mcp_servers.is_empty());
}

#[test]
fn settings_without_public_addresses_decode_with_none_and_none_are_left_out() {
    let mut json = serde_json::to_value(settings()).unwrap();
    assert_eq!(
        json["public_addresses"],
        json!(["203.0.113.7:7447", "wss://box.example.com"])
    );
    json.as_object_mut().unwrap().remove("public_addresses");
    let decoded: DaemonSettings = serde_json::from_value(json).unwrap();
    assert!(decoded.public_addresses.is_empty());
    let encoded = serde_json::to_value(&decoded).unwrap();
    assert!(encoded.get("public_addresses").is_none());
}

#[test]
fn mcp_transports_are_tagged_by_type() {
    let json = serde_json::to_value(&settings().mcp_servers[0]).unwrap();
    assert_eq!(json["transport"]["type"], "stdio");
    assert_eq!(
        json["transport"]["secrets"],
        json!(["GITHUB_PERSONAL_ACCESS_TOKEN"])
    );
    let http: McpTransport =
        serde_json::from_value(json!({"type": "http", "url": "https://x.example/mcp"})).unwrap();
    assert_eq!(
        http,
        McpTransport::Http {
            url: "https://x.example/mcp".into(),
            headers: Default::default(),
        }
    );
}

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn traced_command() -> Command {
    Command {
        id: CommandId::new("01J9COMMAND"),
        body: CommandBody::Interrupt {
            session_id: SessionId::new("01J9SESSION"),
        },
        trace: Some(TRACEPARENT.into()),
    }
}

#[test]
fn a_traced_command_carries_its_traceparent() {
    let message = ClientMessage::Command(traced_command());
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(json["trace"], TRACEPARENT);
    assert_round_trips(&message);
    assert_valid(&client_schema(), &[message]);
}

#[test]
fn an_untraced_command_leaves_the_trace_out() {
    let mut command = traced_command();
    command.trace = None;
    let json = serde_json::to_value(ClientMessage::Command(command)).unwrap();
    assert!(json.get("trace").is_none(), "{json}");
}

#[test]
fn a_command_from_a_client_before_traces_decodes_untraced() {
    let decoded: ClientMessage = serde_json::from_value(json!({
        "type": "command",
        "id": "01J9COMMAND",
        "body": {"type": "interrupt", "session_id": "01J9SESSION"}
    }))
    .unwrap();
    let mut command = traced_command();
    command.trace = None;
    assert_eq!(decoded, ClientMessage::Command(command));
}

/// A peer ignores a field it does not know, as one before traces ignores `trace`; this
/// build's own types show it by ignoring a field from after them.
#[test]
fn a_command_with_a_field_from_a_newer_client_still_decodes() {
    let mut json = serde_json::to_value(ClientMessage::Command(traced_command())).unwrap();
    json["baggage"] = json!("sampled=1");
    let decoded: ClientMessage = serde_json::from_value(json).unwrap();
    assert_eq!(decoded, ClientMessage::Command(traced_command()));
}

#[test]
fn settings_without_telemetry_decode_with_it_off() {
    let mut json = serde_json::to_value(settings()).unwrap();
    assert_eq!(json["telemetry"]["enabled"], true);
    json.as_object_mut().unwrap().remove("telemetry");
    let decoded: DaemonSettings = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.telemetry, TelemetrySettings::default());
    assert!(!decoded.telemetry.enabled);
    let encoded = serde_json::to_value(&decoded.telemetry).unwrap();
    assert_eq!(encoded, json!({"enabled": false}));
}

#[test]
fn settings_without_follow_ups_decode_with_their_defaults() {
    let mut json = serde_json::to_value(settings()).unwrap();
    json.as_object_mut().unwrap().remove("follow_ups");
    let decoded: DaemonSettings = serde_json::from_value(json).unwrap();
    assert_eq!(
        decoded.follow_ups,
        FollowUpSettings {
            pr_events: true,
            stall_after_secs: 0,
            max_stall_nudges: 2,
        }
    );
}

#[test]
fn queue_edits_and_queues_have_their_wire_form() {
    let session_id = SessionId::new("s1");
    let prompt_id = PromptId::new("p1");
    let wire = |body: CommandBody| serde_json::to_value(body).unwrap();
    assert_eq!(
        wire(CommandBody::RemoveQueued {
            session_id: session_id.clone(),
            prompt_id: prompt_id.clone(),
        }),
        json!({ "type": "remove_queued", "session_id": "s1", "prompt_id": "p1" })
    );
    assert_eq!(
        wire(CommandBody::MoveQueued {
            session_id: session_id.clone(),
            prompt_id: prompt_id.clone(),
            before: Some(PromptId::new("p0")),
        }),
        json!({ "type": "move_queued", "session_id": "s1", "prompt_id": "p1", "before": "p0" })
    );
    let to_end = json!({ "type": "move_queued", "session_id": "s1", "prompt_id": "p1" });
    assert_eq!(
        serde_json::from_value::<CommandBody>(to_end.clone()).unwrap(),
        CommandBody::MoveQueued {
            session_id: session_id.clone(),
            prompt_id: prompt_id.clone(),
            before: None,
        }
    );
    assert_eq!(
        wire(CommandBody::MoveQueued {
            session_id: session_id.clone(),
            prompt_id: prompt_id.clone(),
            before: None,
        }),
        to_end
    );
    assert_eq!(
        wire(CommandBody::SendQueuedNow {
            session_id: session_id.clone(),
            prompt_id: prompt_id.clone(),
        }),
        json!({ "type": "send_queued_now", "session_id": "s1", "prompt_id": "p1" })
    );
    assert_eq!(
        wire(CommandBody::MergeQueued {
            session_id,
            prompt_ids: vec![prompt_id, PromptId::new("p2")],
        }),
        json!({ "type": "merge_queued", "session_id": "s1", "prompt_ids": ["p1", "p2"] })
    );

    // A head without a queue omits it, and one from before queues decodes with none.
    let head = json!({
        "session_id": "s1", "head_seq": 3, "status": "idle", "account_id": "main",
        "children_need_you": 0,
    });
    let decoded: SessionHead = serde_json::from_value(head.clone()).unwrap();
    assert!(decoded.queue.is_empty());
    assert_eq!(serde_json::to_value(&decoded).unwrap(), head);
    let queued = QueuedPrompt {
        prompt_id: PromptId::new("p1"),
        text: "next".into(),
        images: 0,
        files: 0,
        by: Some(UserId::new("u1")),
        agent_message: None,
    };
    assert_eq!(
        serde_json::to_value(&queued).unwrap(),
        json!({ "prompt_id": "p1", "text": "next", "images": 0, "files": 0, "by": "u1" })
    );
    // A queued prompt from a daemon that counts no files has none.
    let decoded: QueuedPrompt = serde_json::from_value(
        json!({ "prompt_id": "p1", "text": "next", "images": 0, "by": "u1" }),
    )
    .unwrap();
    assert_eq!(decoded, queued);
}

/// Every setting, set to something other than its default.
fn settings() -> DaemonSettings {
    DaemonSettings {
        listen: vec!["127.0.0.1:7447".into(), "100.64.0.7:7447".into()],
        public_addresses: vec!["203.0.113.7:7447".into(), "wss://box.example.com".into()],
        log: LogSettings {
            level: "herder_daemon=debug,info".into(),
            format: LogFormat::Pretty,
        },
        binaries: vec![ProviderBinary {
            provider: Provider::Claude,
            binary: "~/.local/bin/claude".into(),
        }],
        failover: FailoverSettings { pin: true },
        titles: TitleSettings {
            enabled: true,
            provider: Some(Provider::Claude),
            model: Some("haiku".into()),
            account: Some(AccountId::new("claude-main")),
        },
        resources: ResourceSettings {
            memory_max_percent: 50,
            memory_high_percent: 75,
            cpu_weight: 200,
            child_cpu_weight: 80,
            nice: 5,
            max_turns: Some(6),
            min_memory_available_mib: 4096,
            max_memory_pressure: 30,
            max_load_percent: 150,
        },
        projects: ProjectDiscovery {
            dir: "~/Projects".into(),
            exclude: vec!["~/Projects/old".into()],
            setup_timeout_secs: 900,
        },
        backup: BackupSettings {
            attachments: true,
            attachments_cap: 2 << 30,
            archive_retention_days: 30,
        },
        follow_ups: FollowUpSettings {
            pr_events: false,
            stall_after_secs: 1800,
            max_stall_nudges: 3,
        },
        mcp_servers: vec![
            McpServerSettings {
                name: "github".into(),
                enabled: true,
                project: None,
                transport: McpTransport::Stdio {
                    command: "github-mcp-server".into(),
                    args: vec!["stdio".into()],
                    env: [("GITHUB_HOST".to_owned(), "github.com".to_owned())].into(),
                    secrets: vec!["GITHUB_PERSONAL_ACCESS_TOKEN".parse().unwrap()],
                },
            },
            McpServerSettings {
                name: "linear".into(),
                enabled: false,
                project: Some(ProjectId::new("github.com/herder-sh/herder")),
                transport: McpTransport::Http {
                    url: "https://mcp.linear.app/mcp".into(),
                    headers: [("Authorization".to_owned(), "Bearer token".to_owned())].into(),
                },
            },
            McpServerSettings {
                name: "legacy".into(),
                enabled: true,
                project: None,
                transport: McpTransport::Sse {
                    url: "http://127.0.0.1:9000/sse".into(),
                    headers: Default::default(),
                },
            },
        ],
        telemetry: TelemetrySettings {
            enabled: true,
            dsn: Some("https://0123456789abcdef@o1.ingest.de.sentry.io/2".into()),
        },
    }
}

#[test]
fn prompts_and_published_artifacts_name_their_attachments() {
    let attachment = |id: &str| Attachment {
        attachment_id: AttachmentId::new(id),
        media_type: FILE_MEDIA_TYPE.into(),
        size: 1,
        name: Some("f.txt".into()),
    };
    let prompt = EventBody::ItemAdded {
        item: item(ItemBody::UserMessage {
            text: "hi".into(),
            attachments: vec![attachment("a1"), attachment("a2")],
        }),
    };
    assert_eq!(prompt.attachments(), [attachment("a1"), attachment("a2")]);
    let artifact = EventBody::ArtifactPublished {
        title: "Log".into(),
        attachment: attachment("a3"),
        version: None,
        url: None,
        expires_at: None,
    };
    assert_eq!(artifact.attachments(), [attachment("a3")]);
    let title = EventBody::TitleChanged {
        title: "t".into(),
        source: TitleSource::User,
    };
    assert!(title.attachments().is_empty());
}

#[test]
fn secret_values_go_out_only_in_put_secret_fetches_and_stores() {
    let value = SecretValue::new("sk_test_123").unwrap();
    assert_eq!(value.expose(), "sk_test_123");
    // Logging a message that carries a value shows none of it.
    let put = CommandBody::PutSecret {
        set: "prod".into(),
        name: "STRIPE_KEY".into(),
        description: "Stripe".into(),
        value: value.clone(),
        assertion: None,
    };
    assert!(!format!("{put:?}").contains("sk_test_123"));
    assert_eq!(
        serde_json::to_value(&put).unwrap(),
        json!({
            "type": "put_secret",
            "set": "prod",
            "name": "STRIPE_KEY",
            "description": "Stripe",
            "value": "sk_test_123",
        })
    );
    for refused in ["", "a\0b"] {
        assert!(SecretValue::new(refused).is_none());
    }
    assert!(SecretValue::new("x".repeat(MAX_SECRET_VALUE_BYTES)).is_some());
    assert!(SecretValue::new("x".repeat(MAX_SECRET_VALUE_BYTES + 1)).is_none());
    // No server message carries a hub's value: the only one in any fixture is the fetch's,
    // and `secret_to_store` carries a host's file to an owner, not a value from the hub.
    for message in server_fixtures() {
        assert!(
            !serde_json::to_string(&message)
                .unwrap()
                .contains("sk_test_123")
        );
    }
}

#[test]
fn a_secret_request_has_its_wire_form() {
    let body = EventBody::ApprovalRequested {
        approval_id: ApprovalId::new("secret-01J9ASK"),
        turn_id: TurnId::new("01J9TURN"),
        tool_call_id: ItemId::new("01J9REQUEST"),
        summary: "Supply GITHUB_SIEM_PAT in coingate".into(),
        routed_to: Route::User,
        reason: None,
        secret: None,
        secret_request: Some(SecretRequest {
            set: "coingate".into(),
            name: "GITHUB_SIEM_PAT".into(),
            description: String::new(),
            replaces: false,
        }),
    };
    let json = serde_json::to_value(&body).unwrap();
    // No description and nothing to replace leave the request at its set and name.
    assert_eq!(
        json["secret_request"],
        json!({ "set": "coingate", "name": "GITHUB_SIEM_PAT" })
    );
    assert!(json.get("secret").is_none());
    assert_eq!(serde_json::from_value::<EventBody>(json).unwrap(), body);
}

#[test]
fn secret_and_set_names_follow_their_rules() {
    for name in ["A", "_", "STRIPE_KEY", "DB_URL_2", "_PRIVATE"] {
        assert!(is_valid_secret_name(name), "{name}");
    }
    for name in ["", "1KEY", "stripe_key", "STRIPE-KEY", "KEY ", "ÄKEY"] {
        assert!(!is_valid_secret_name(name), "{name}");
    }
    assert!(is_valid_secret_name(&"A".repeat(MAX_SECRET_NAME_BYTES)));
    assert!(!is_valid_secret_name(
        &"A".repeat(MAX_SECRET_NAME_BYTES + 1)
    ));
    for set in ["personal", "coingate-prod", "p2"] {
        assert!(is_valid_secret_set_name(set), "{set}");
    }
    for set in ["", "Prod", "-prod", "prod-", "a--b", "a_b", "a/b"] {
        assert!(!is_valid_secret_set_name(set), "{set}");
    }
}

#[test]
fn secret_refs_are_name_or_set_slash_name() {
    let bare: SecretRef = "STRIPE_KEY".parse().unwrap();
    assert_eq!(bare.set, None);
    assert_eq!(bare.name, "STRIPE_KEY");
    let qualified: SecretRef = "coingate-prod/DB_URL".parse().unwrap();
    assert_eq!(qualified.set.as_deref(), Some("coingate-prod"));
    assert_eq!(qualified.name, "DB_URL");
    assert_eq!(qualified.to_string(), "coingate-prod/DB_URL");
    assert_eq!(
        serde_json::to_value(&qualified).unwrap(),
        json!("coingate-prod/DB_URL")
    );
    for refused in [
        "",
        "db_url",
        "prod/",
        "/DB_URL",
        "Prod/DB_URL",
        "a/b/C",
        "prod DB_URL",
    ] {
        assert!(refused.parse::<SecretRef>().is_err(), "{refused}");
        assert!(serde_json::from_value::<SecretRef>(json!(refused)).is_err());
    }
}

#[test]
fn secret_fetches_have_their_wire_form() {
    let fetch = HostMessage::FetchSecrets(SecretFetch {
        request_id: 8,
        session_id: SessionId::new("01J9SESSION"),
        secrets: vec!["prod/DB_URL".parse().unwrap()],
    });
    assert_eq!(
        serde_json::to_value(&fetch).unwrap(),
        json!({
            "type": "fetch_secrets",
            "request_id": 8,
            "session_id": "01J9SESSION",
            "secrets": ["prod/DB_URL"],
        })
    );
    let for_host = HostMessage::FetchHostSecrets(HostSecretFetch {
        request_id: 9,
        purpose: "bot:trip1-team".into(),
        secrets: vec!["SLACK_BOT_TOKEN".parse().unwrap()],
    });
    assert_eq!(
        serde_json::to_value(&for_host).unwrap(),
        json!({
            "type": "fetch_host_secrets",
            "request_id": 9,
            "purpose": "bot:trip1-team",
            "secrets": ["SLACK_BOT_TOKEN"],
        })
    );
    for state in [
        HostSecretsState::Ok,
        HostSecretsState::WaitingForHub,
        HostSecretsState::Denied {
            error: SecretError {
                code: SecretErrorCode::NotGranted,
                message: "the set bots is not granted to this host for host use".into(),
                secret: Some("bots/SLACK_BOT_TOKEN".parse().unwrap()),
                candidates: Vec::new(),
            },
        },
    ] {
        let wire = serde_json::to_value(&state).unwrap();
        assert_eq!(
            serde_json::from_value::<HostSecretsState>(wire).unwrap(),
            state
        );
    }
    assert_eq!(
        serde_json::to_value(HostSecretsState::WaitingForHub).unwrap(),
        json!({ "state": "waiting_for_hub" })
    );
    for purpose in ["bot:trip1-team", "a", "mail.smtp_1"] {
        assert!(is_valid_secret_purpose(purpose), "{purpose}");
    }
    for purpose in ["", "Bot:x", "bot x", "bot/x", &"a".repeat(65)] {
        assert!(!is_valid_secret_purpose(purpose), "{purpose}");
    }
    let refused = HubMessage::SecretsRefused {
        request_id: 8,
        error: SecretError {
            code: SecretErrorCode::NotGranted,
            message: "set prod is not granted to this host".into(),
            secret: Some("prod/DB_URL".parse().unwrap()),
            candidates: Vec::new(),
        },
    };
    assert_eq!(
        serde_json::to_value(&refused).unwrap(),
        json!({
            "type": "secrets_refused",
            "request_id": 8,
            "error": {
                "code": "not_granted",
                "message": "set prod is not granted to this host",
                "secret": "prod/DB_URL",
            },
        })
    );
}

#[test]
fn legacy_artifact_publication_preserves_its_link_and_attachment() {
    let legacy = json!({
        "type": "artifact_published",
        "title": "Report",
        "attachment": {
            "attachment_id": "old-file",
            "media_type": FILE_MEDIA_TYPE,
            "size": 20,
            "name": "report.html"
        },
        "url": "https://example.com/old-link",
        "expires_at": "2026-10-11T17:57:01Z"
    });
    let body: EventBody = serde_json::from_value(legacy.clone()).unwrap();
    assert!(matches!(
        body,
        EventBody::ArtifactPublished { version: None, .. }
    ));
    assert_eq!(
        body.attachments()[0].attachment_id,
        AttachmentId::new("old-file")
    );
    assert_eq!(serde_json::to_value(body).unwrap(), legacy);
}

#[test]
fn web_artifact_versions_round_trip_and_require_the_expected_head() {
    let first = ArtifactVersion {
        artifact_id: ArtifactId::new("report"),
        version_id: ArtifactVersionId::new("v1"),
        base_version_id: None,
    };
    let edit = ArtifactVersion {
        artifact_id: first.artifact_id.clone(),
        version_id: ArtifactVersionId::new("v2"),
        base_version_id: Some(first.version_id.clone()),
    };
    assert!(first.matches_head(None));
    assert!(!first.matches_head(Some(&first.version_id)));
    assert!(edit.matches_head(Some(&first.version_id)));
    assert!(!edit.matches_head(Some(&ArtifactVersionId::new("competing-edit"))));
    assert!(!edit.matches_head(None));

    let messages = [first, edit].map(|version| {
        event(
            1,
            None,
            EventBody::ArtifactPublished {
                title: "Report".into(),
                attachment: Attachment {
                    attachment_id: AttachmentId::new("file"),
                    media_type: FILE_MEDIA_TYPE.into(),
                    size: 20,
                    name: Some("report.html".into()),
                },
                version: Some(version),
                url: Some("https://example.com/a/report".into()),
                expires_at: None,
            },
        )
    });
    assert_valid(&server_schema(), &messages);
    for message in messages {
        let wire = serde_json::to_value(&message).unwrap();
        assert_eq!(
            serde_json::from_value::<ServerMessage>(wire).unwrap(),
            message
        );
    }
}

#[test]
fn artifact_edit_fields_stay_compatible() {
    // A publication without an edit carries no `edit`, so older hubs read it unchanged.
    let publication = host_fixtures()
        .into_iter()
        .find(|message| matches!(message, HostMessage::PublishArtifact { edit: None, .. }))
        .unwrap();
    let value = serde_json::to_value(&publication).unwrap();
    assert!(value.get("edit").is_none());
    // A build without the edit messages skips them rather than failing the connection.
    let editors = json!({ "type": "artifact_editors", "people": [] });
    assert_eq!(
        serde_json::from_value::<HubMessage>(json!({ "type": "edit_artifact_v2" })).unwrap(),
        HubMessage::Unknown
    );
    assert!(matches!(
        serde_json::from_value::<HostMessage>(editors).unwrap(),
        HostMessage::ArtifactEditors { people } if people.is_empty()
    ));
}
