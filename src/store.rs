//! Where chats are kept. The app only uses the [`ChatStore`] trait: [`MemoryStore`] for temporary chats (RAM
//! only, wiped on delete and drop) and [`crate::vault::Vault`] for saved ones (encrypted files).

use zeroize::Zeroize;

use crate::session::{ChatId, Compose, Mode, Session};

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ChatSummary {
    pub id: ChatId,
    pub title: String,
    pub mode: Mode,
    pub messages: usize,
    /// unix seconds
    pub updated: u64,
    /// 0: in none
    pub folder: u64,
    /// a chat, or a set of pictures or clips
    pub kind: Compose,
}

#[derive(Debug)]
#[allow(dead_code)]
pub enum StoreError {
    NotFound,
    Io(String),
}

#[allow(dead_code)]
pub trait ChatStore {
    fn list(&self) -> Vec<ChatSummary>;
    fn load(&self, id: ChatId) -> Result<Session, StoreError>;
    /// Insert or replace the chat with this id.
    fn save(&mut self, chat: &Session) -> Result<(), StoreError>;
    fn delete(&mut self, id: ChatId) -> Result<(), StoreError>;
}

/// Chats held in this process's memory only.
#[derive(Default)]
pub struct MemoryStore {
    chats: Vec<Session>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wipe every chat held here.
    pub fn wipe(&mut self) {
        for c in self.chats.iter_mut() {
            c.zeroize();
        }
        self.chats.clear();
    }
}

impl ChatStore for MemoryStore {
    fn list(&self) -> Vec<ChatSummary> {
        self.chats.iter().map(|c| ChatSummary { id: c.id, title: c.title(), mode: c.mode, messages: c.messages.len(), updated: c.updated, folder: c.folder, kind: c.compose }).collect()
    }

    fn load(&self, id: ChatId) -> Result<Session, StoreError> {
        self.chats.iter().find(|c| c.id == id).cloned().ok_or(StoreError::NotFound)
    }

    fn save(&mut self, chat: &Session) -> Result<(), StoreError> {
        match self.chats.iter_mut().find(|c| c.id == chat.id) {
            // replace in place: the old copy is dropped, which wipes it
            Some(c) => *c = chat.clone(),
            None => self.chats.push(chat.clone()),
        }
        Ok(())
    }

    fn delete(&mut self, id: ChatId) -> Result<(), StoreError> {
        let i = self.chats.iter().position(|c| c.id == id).ok_or(StoreError::NotFound)?;
        let mut c = self.chats.remove(i);
        c.zeroize();
        Ok(())
    }
}

impl Drop for MemoryStore {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let mut st = MemoryStore::new();
        let mut s = Session::new(Mode::Temporary);
        s.push_user("first question");
        st.save(&s).unwrap();
        s.push_user("second");
        st.save(&s).unwrap();
        assert_eq!(st.list().len(), 1);
        assert_eq!(st.list()[0].messages, 2);
        assert_eq!(st.list()[0].title, "first question");
        assert_eq!(st.load(s.id).unwrap().messages.len(), 2);
        st.delete(s.id).unwrap();
        assert!(st.list().is_empty());
        assert!(matches!(st.load(s.id), Err(StoreError::NotFound)));
    }
}
