use super::session::{ApprovalId, Session};
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;
use topic::{Result, TopicError, TopicHandle};

pub struct Cache {
    sessions: BTreeMap<String, Session>,
    current: String,
    idle: VecDeque<String>,
    limit: NonZeroUsize,
}

impl Cache {
    pub fn new(limit: NonZeroUsize, current: String) -> Self {
        Self {
            sessions: BTreeMap::new(),
            current,
            idle: VecDeque::new(),
            limit,
        }
    }

    pub fn id(&self) -> &str {
        &self.current
    }

    pub fn sessions(&self) -> &BTreeMap<String, Session> {
        &self.sessions
    }

    pub fn start(&mut self, id: String) {
        self.current = id;
    }

    pub fn idle(&self, id: &str) -> bool {
        self.sessions.get(id).is_some_and(|s| !s.view.busy())
    }

    pub async fn load_current(&mut self, topic: &TopicHandle) -> Result<()> {
        let id = self.current.clone();
        self.load(topic, &id).await
    }

    async fn load(&mut self, topic: &TopicHandle, id: &str) -> Result<()> {
        self.forget(id);
        if !self.sessions.contains_key(id) {
            let handle = topic.open_session(id).await?;
            let session = Session::open(topic.id(), id, handle).await?;
            self.sessions.insert(id.to_owned(), session);
            self.touch(id);
        }
        Ok(())
    }

    pub fn forget(&mut self, id: &str) -> bool {
        if self.sessions.get(id).is_some_and(|s| s.handle.is_stopped()) {
            self.sessions.remove(id);
            self.idle.retain(|key| key != id);
            return true;
        }
        false
    }

    pub async fn observe(&mut self, topic: &TopicHandle, id: &str) -> Result<()> {
        self.forget(id);
        if let Some(session) = self.sessions.get_mut(id) {
            session.refresh(true).await?;
        } else if let Some(handle) = topic.active_session(id).await? {
            let session = Session::open(topic.id(), id, handle).await?;
            self.sessions.insert(id.to_owned(), session);
        } else {
            return Ok(());
        }
        self.touch(id);
        self.trim(topic).await
    }

    pub async fn resync(&mut self, topic: &TopicHandle) -> Result<()> {
        let ids = topic.open_session_ids().await?;
        self.sessions
            .retain(|_, session| !session.handle.is_stopped());
        self.idle.retain(|id| self.sessions.contains_key(id));
        for id in ids {
            if let Err(error) = self.observe(topic, &id).await {
                tracing::warn!(%error, "Failed to resync session");
            }
        }
        Ok(())
    }

    pub async fn decide(
        &mut self,
        topic: &TopicHandle,
        id: &ApprovalId,
        allow: bool,
    ) -> Result<()> {
        if id.topic != topic.id() || self.forget(&id.session) {
            return Ok(());
        }
        let Some(session) = self.sessions.get_mut(&id.session) else {
            return Ok(());
        };
        if session
            .approvals
            .get(&id.node)
            .is_some_and(|item| &item.id == id)
        {
            if allow {
                session.handle.approve(id.node, id.call_id.clone()).await?;
            } else {
                session
                    .handle
                    .deny(id.node, id.call_id.clone(), "denied by user")
                    .await?;
            }
        }
        session.refresh(true).await?;
        self.touch(&id.session);
        self.trim(topic).await
    }

    pub async fn resume(&mut self, topic: &TopicHandle, id: String) -> Result<()> {
        self.load(topic, &id).await?;
        if let Some(session) = self.sessions.get_mut(&id) {
            session.refresh(true).await?;
        }
        self.touch(&id);
        let previous = std::mem::replace(&mut self.current, id);
        if let Err(error) = self.trim(topic).await {
            self.current = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn current_mut(&mut self) -> Result<&mut Session> {
        self.sessions
            .get_mut(&self.current)
            .ok_or_else(|| TopicError::MissingSession(self.current.clone()))
    }

    pub async fn sync(&mut self, topic: &TopicHandle) -> Result<()> {
        self.current_mut()?.refresh(true).await?;
        let id = self.current.clone();
        self.touch(&id);
        self.trim(topic).await
    }

    fn touch(&mut self, id: &str) {
        self.idle.retain(|key| key != id);
        if !self.sessions[id].view.busy() {
            self.idle.push_back(id.to_owned());
        }
    }

    pub async fn refresh(&mut self, topic: &TopicHandle) -> Result<bool> {
        let mut changed = false;
        let mut completed = Vec::new();
        for (id, session) in &mut self.sessions {
            if !session.view.busy() {
                continue;
            }
            let pending = !session.approvals.is_empty();
            if session.refresh(false).await? {
                if !session.view.busy() {
                    completed.push(id.clone());
                }
                changed |= *id == self.current || pending || !session.approvals.is_empty();
            }
        }
        for id in &completed {
            self.touch(id);
        }
        self.trim(topic).await?;
        Ok(changed || !completed.is_empty())
    }

    pub fn idle_count(&self) -> usize {
        self.idle.len()
    }

    async fn trim(&mut self, topic: &TopicHandle) -> Result<()> {
        while self.idle.len() > self.limit.get() {
            let index = usize::from(self.idle[0] == self.current);
            let id = self.idle[index].clone();
            match topic.close_idle_session(&id).await {
                Ok(()) | Err(TopicError::MissingSession(_)) => {
                    self.sessions.remove(&id);
                    self.idle.remove(index);
                }
                Err(TopicError::ActiveSession) => {
                    if let Some(session) = self.sessions.get_mut(&id) {
                        session.refresh(true).await?;
                    }
                    self.touch(&id);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
