//! [`NodeMap`]: a graph's nodes by id, in the order they were added (Python's `dict`).

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::node::Node;

/// Nodes by id, iterated in insertion order.
#[derive(Default)]
pub struct NodeMap {
    entries: Vec<(Arc<str>, Box<dyn Node>)>,
    index: HashMap<Arc<str>, usize>,
}

impl NodeMap {
    /// No nodes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a node under its id; gives the node back if the id is taken.
    ///
    /// # Errors
    /// The node, if a node of that id is already there.
    pub fn insert(&mut self, node: Box<dyn Node>) -> Result<(), Box<dyn Node>> {
        let id: Arc<str> = Arc::from(node.id());
        if self.index.contains_key(&id) {
            return Err(node);
        }
        self.index.insert(Arc::clone(&id), self.entries.len());
        self.entries.push((id, node));
        Ok(())
    }

    /// The node of an id.
    pub fn get(&self, id: &str) -> Option<&dyn Node> {
        self.index.get(id).map(|&i| &*self.entries[i].1)
    }

    /// The node of an id, writable.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut Box<dyn Node>> {
        let i = *self.index.get(id)?;
        Some(&mut self.entries[i].1)
    }

    /// Whether a node has that id.
    pub fn contains(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    /// The id as the map holds it (shared).
    pub fn key(&self, id: &str) -> Option<&Arc<str>> {
        self.index.get(id).map(|&i| &self.entries[i].0)
    }

    /// Ids and nodes, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&Arc<str>, &dyn Node)> {
        self.entries.iter().map(|(id, n)| (id, &**n))
    }

    /// Ids, in insertion order.
    pub fn ids(&self) -> impl Iterator<Item = &Arc<str>> {
        self.entries.iter().map(|(id, _)| id)
    }

    /// How many nodes.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The nodes, in insertion order, emptying the map.
    pub fn into_vec(self) -> Vec<(Arc<str>, Box<dyn Node>)> {
        self.entries
    }
}

impl fmt::Debug for NodeMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|(id, _)| id))
            .finish()
    }
}
