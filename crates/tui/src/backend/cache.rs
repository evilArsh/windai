use super::session::Session;
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;
use topic::{Result, TopicError, TopicHandle};

pub struct Cache {
    pub sessions: BTreeMap<String, Session>,
    pub current: String,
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

    pub async fn load(&mut self, topic: &TopicHandle, id: &str) -> Result<()> {
        if !self.sessions.contains_key(id) {
            let handle = topic.open_session(id).await?;
            let session = Session::open(handle).await?;
            self.sessions.insert(id.to_owned(), session);
            self.idle.push_back(id.to_owned());
        }
        Ok(())
    }

    pub async fn resume(&mut self, topic: &TopicHandle, id: String) -> Result<()> {
        self.load(topic, &id).await?;
        self.touch(&id);
        self.current = id;
        self.trim(topic).await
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
            if session.refresh(false).await? {
                if !session.view.busy() {
                    completed.push(id.clone());
                }
                changed |= *id == self.current;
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
            let id = &self.idle[index];
            topic.close_session(id).await?;
            self.sessions.remove(id);
            self.idle.remove(index);
        }
        Ok(())
    }
}
