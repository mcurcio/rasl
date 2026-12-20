//! [`PortSpecs`]: a node's inputs or outputs, in declaration order. A port of
//! `graph/ports/group.py`.

use std::borrow::Cow;

/// A node's ports of one direction, in order, with the one a bare `connect` uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortSpecs<S> {
    ports: Vec<(Cow<'static, str>, S)>,
    default: Option<usize>,
}

impl<S> Default for PortSpecs<S> {
    fn default() -> Self {
        Self {
            ports: Vec::new(),
            default: None,
        }
    }
}

impl<S> PortSpecs<S> {
    /// No ports.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Ports in order; the default is the only one when there is one (Python: a group of
    /// one port defaults to it).
    ///
    /// # Panics
    /// If two ports share a name (a programming error; Python's keyword arguments cannot).
    pub fn new(ports: impl IntoIterator<Item = (impl Into<Cow<'static, str>>, S)>) -> Self {
        let ports: Vec<_> = ports.into_iter().map(|(n, s)| (n.into(), s)).collect();
        for (i, (name, _)) in ports.iter().enumerate() {
            assert!(
                !ports[..i].iter().any(|(other, _)| other == name),
                "port {name:?} is declared twice"
            );
        }
        let default = if ports.len() == 1 { Some(0) } else { None };
        Self { ports, default }
    }

    /// Name the default port.
    ///
    /// # Panics
    /// If no port has that name.
    pub fn with_default(mut self, name: &str) -> Self {
        self.default = Some(
            self.index_of(name)
                .unwrap_or_else(|| panic!("no port {name}")),
        );
        self
    }

    /// Add a port at the end (a node whose ports follow its config).
    pub fn push(&mut self, name: impl Into<Cow<'static, str>>, spec: S) {
        self.ports.push((name.into(), spec));
        self.default = if self.ports.len() == 1 {
            Some(0)
        } else {
            self.default
        };
    }

    /// The port's position.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.ports.iter().position(|(n, _)| n == name)
    }

    /// The spec of a port.
    pub fn get(&self, name: &str) -> Option<&S> {
        self.ports.iter().find(|(n, _)| n == name).map(|(_, s)| s)
    }

    /// The default port's name and spec.
    pub fn get_default(&self) -> Option<(&str, &S)> {
        self.default
            .map(|i| (self.ports[i].0.as_ref(), &self.ports[i].1))
    }

    /// Whether a port of that name exists.
    pub fn contains(&self, name: &str) -> bool {
        self.index_of(name).is_some()
    }

    /// The names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.ports.iter().map(|(n, _)| n.as_ref())
    }

    /// Names and specs, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &S)> {
        self.ports.iter().map(|(n, s)| (n.as_ref(), s))
    }

    /// How many ports.
    pub fn len(&self) -> usize {
        self.ports.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.ports.is_empty()
    }
}
