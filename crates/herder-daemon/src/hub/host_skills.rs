//! The host side of skills on the hub (`docs/specs/hub-skills.md`), for one replication
//! connection: writes forwarded from [`crate::skills::Skills`] and the hub's answers, the
//! hub's library as it arrives, and the upload of this host's own skills when it first links.
//!
//! The hub sends its library before it answers a write, so by the time a write is answered
//! here its library is mirrored. On a first link, the first library the hub sends is not
//! mirrored at once: the host's own skills the hub lacks go up first, and the library mirrored
//! is the one that follows the last upload's answer, which holds them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use herder_protocol::{HostMessage, HubSkill, SkillWrite, SkillWriteOutcome, SkillWriteResult};
use tokio::sync::oneshot;
use tracing::warn;

use crate::skills::{Forward, Skills};

/// What one connection knows of the skill library's traffic.
pub(super) struct SkillsSync {
    skills: Option<Arc<Skills>>,
    /// Writes sent, by request id, with where their answer goes.
    pending: HashMap<u64, oneshot::Sender<SkillWriteOutcome>>,
    /// Uploads sent and not answered yet.
    uploading: HashSet<u64>,
    /// The hub's latest library, held while uploads are out.
    held: Option<Vec<HubSkill>>,
    requests: u64,
}

impl SkillsSync {
    /// For a connection of a daemon with `skills`, if it has a library.
    pub(super) fn new(skills: Option<Arc<Skills>>) -> Self {
        Self {
            skills,
            pending: HashMap::new(),
            uploading: HashSet::new(),
            held: None,
            requests: 0,
        }
    }

    /// The message that carries `forward` to the hub.
    pub(super) fn forward(&mut self, forward: Forward) -> HostMessage {
        let request_id = self.request_id();
        // A client that gave up is no longer waiting.
        self.pending.retain(|_, answer| !answer.is_closed());
        self.pending.insert(request_id, forward.answer);
        HostMessage::SkillWrite(SkillWrite {
            request_id,
            write: forward.write,
        })
    }

    /// Takes the hub's library: mirrors it, unless uploads are out or due first; returns the
    /// uploads to send.
    pub(super) async fn library(&mut self, library: Vec<HubSkill>) -> Vec<HostMessage> {
        let Some(skills) = self.skills.clone() else {
            return Vec::new();
        };
        if !self.uploading.is_empty() {
            self.held = Some(library);
            return Vec::new();
        }
        let uploads = skills.uploads(&library).await;
        if uploads.is_empty() {
            skills.mirror(library).await;
            return Vec::new();
        }
        self.held = Some(library);
        uploads
            .into_iter()
            .map(|write| {
                let request_id = self.request_id();
                self.uploading.insert(request_id);
                HostMessage::SkillWrite(SkillWrite { request_id, write })
            })
            .collect()
    }

    /// Takes the hub's answer to a write: to the client that sent it, or, for the last upload
    /// out, mirrors the library held meanwhile.
    pub(super) async fn result(&mut self, result: SkillWriteResult) {
        if let Some(answer) = self.pending.remove(&result.request_id) {
            let _ = answer.send(result.outcome);
            return;
        }
        if !self.uploading.remove(&result.request_id) {
            return;
        }
        if let SkillWriteOutcome::Refused { error } = &result.outcome {
            warn!(
                "the hub refused one of this host's skills: {}",
                error.message
            );
        }
        if self.uploading.is_empty()
            && let (Some(skills), Some(library)) = (&self.skills, self.held.take())
        {
            skills.mirror(library).await;
        }
    }

    fn request_id(&mut self) -> u64 {
        self.requests += 1;
        self.requests
    }
}
