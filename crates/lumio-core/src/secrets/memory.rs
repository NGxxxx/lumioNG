use super::SecretStore;
use std::cell::RefCell;
use std::collections::HashMap;

/// In-memory store for tests; `broken` makes every call fail like a locked keychain.
#[derive(Default)]
pub struct MemoryStore {
    pub items: RefCell<HashMap<u32, String>>,
    pub broken: bool,
    pub writes: RefCell<u32>,
    pub tokens: RefCell<HashMap<u32, String>>,
}

impl super::TokenStore for MemoryStore {
    fn token_get(&self, id: u32) -> Result<Option<String>, String> {
        if self.broken {
            return Err("locked".into());
        }
        Ok(self.tokens.borrow().get(&id).cloned())
    }
    fn token_set(&self, id: u32, value: &str) -> Result<(), String> {
        if self.broken {
            return Err("locked".into());
        }
        self.tokens.borrow_mut().insert(id, value.to_string());
        Ok(())
    }
    fn token_delete(&self, id: u32) -> Result<(), String> {
        self.tokens.borrow_mut().remove(&id);
        Ok(())
    }
}

impl SecretStore for MemoryStore {
    fn available(&self) -> bool {
        !self.broken
    }
    fn get(&self, id: u32) -> Result<Option<String>, String> {
        if self.broken {
            return Err("locked".into());
        }
        Ok(self.items.borrow().get(&id).cloned())
    }
    fn set(&self, id: u32, value: &str) -> Result<(), String> {
        if self.broken {
            return Err("locked".into());
        }
        *self.writes.borrow_mut() += 1;
        self.items.borrow_mut().insert(id, value.to_string());
        Ok(())
    }
    fn delete(&self, id: u32) -> Result<(), String> {
        if self.broken {
            return Err("locked".into());
        }
        self.items.borrow_mut().remove(&id);
        Ok(())
    }
}
