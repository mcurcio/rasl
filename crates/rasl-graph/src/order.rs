//! The order nodes run in, and what to do about cycles. A port of `graph/order.py`.
//!
//! A graph may hold cycles. [`toposort_with_cycles`] orders the nodes anyway and reports
//! the cycles; [`find_back_edges`] picks the edges that close them. An edge into a feedback
//! port is always a back edge and is left out of the cycle search.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::edge::Edge;

/// An edge as `(source, source_port, target, target_port)`, as the plan keys back edges.
pub type EdgeKey = (Arc<str>, Arc<str>, Arc<str>, Arc<str>);

/// The key of an edge.
pub fn edge_key(edge: &Edge) -> EdgeKey {
    (
        Arc::clone(&edge.source),
        Arc::clone(&edge.source_port),
        Arc::clone(&edge.target),
        Arc::clone(&edge.target_port),
    )
}

/// Every cycle in the graph by Tarjan's strongly connected components, in Python's order:
/// components of more than one node, or one node with an edge to itself. Each cycle lists
/// its nodes in the order the search popped them.
pub fn find_cycles<S: AsRef<str>>(nodes: &[S], edges: &[Edge]) -> Vec<Vec<String>> {
    let names: Vec<&str> = nodes.iter().map(AsRef::as_ref).collect();
    let index_of: HashMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
    for edge in edges {
        if let (Some(&s), Some(&t)) = (index_of.get(&*edge.source), index_of.get(&*edge.target)) {
            adjacency[s].push(t);
        }
    }

    struct Tarjan<'a> {
        adjacency: &'a [Vec<usize>],
        counter: usize,
        index: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        stack: Vec<usize>,
        on_stack: Vec<bool>,
        sccs: Vec<Vec<usize>>,
    }

    impl Tarjan<'_> {
        fn strongconnect(&mut self, node: usize) {
            self.index[node] = Some(self.counter);
            self.lowlink[node] = self.counter;
            self.counter += 1;
            self.stack.push(node);
            self.on_stack[node] = true;
            for i in 0..self.adjacency[node].len() {
                let neighbor = self.adjacency[node][i];
                match self.index[neighbor] {
                    None => {
                        self.strongconnect(neighbor);
                        self.lowlink[node] = self.lowlink[node].min(self.lowlink[neighbor]);
                    }
                    Some(idx) if self.on_stack[neighbor] => {
                        self.lowlink[node] = self.lowlink[node].min(idx);
                    }
                    Some(_) => {}
                }
            }
            if Some(self.lowlink[node]) == self.index[node] {
                let mut scc = Vec::new();
                loop {
                    let w = self.stack.pop().expect("node is on the stack");
                    self.on_stack[w] = false;
                    scc.push(w);
                    if w == node {
                        break;
                    }
                }
                if scc.len() > 1 || self.adjacency[scc[0]].contains(&scc[0]) {
                    self.sccs.push(scc);
                }
            }
        }
    }

    let n = names.len();
    let mut tarjan = Tarjan {
        adjacency: &adjacency,
        counter: 0,
        index: vec![None; n],
        lowlink: vec![0; n],
        stack: Vec::new(),
        on_stack: vec![false; n],
        sccs: Vec::new(),
    };
    for node in 0..n {
        if tarjan.index[node].is_none() {
            tarjan.strongconnect(node);
        }
    }
    tarjan
        .sccs
        .into_iter()
        .map(|scc| scc.into_iter().map(|i| names[i].to_string()).collect())
        .collect()
}

/// The order to run the nodes in, and the cycles found.
///
/// Kahn's algorithm; when no node is left without unvisited predecessors, a cycle is broken
/// at its first remaining node in the order of `nodes`, so the same graph gets the same
/// order in every process.
pub fn toposort_with_cycles<S: AsRef<str>>(
    nodes: &[S],
    edges: &[Edge],
) -> (Vec<Arc<str>>, Vec<Vec<String>>) {
    let cycles = find_cycles(nodes, edges);
    let cyclic: HashSet<&str> = cycles.iter().flatten().map(String::as_str).collect();
    let names: Vec<&str> = nodes.iter().map(AsRef::as_ref).collect();
    let index_of: HashMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();

    let mut indegree = vec![0usize; names.len()];
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
    for edge in edges {
        if let (Some(&s), Some(&t)) = (index_of.get(&*edge.source), index_of.get(&*edge.target)) {
            indegree[t] += 1;
            adjacency[s].push(t);
        }
    }

    let mut queue: VecDeque<usize> = (0..names.len()).filter(|&i| indegree[i] == 0).collect();
    let mut remaining = vec![true; names.len()];
    let mut left = names.len();
    let mut order = Vec::with_capacity(names.len());

    while left > 0 {
        let node = match queue.pop_front() {
            Some(node) => node,
            None => (0..names.len())
                .find(|&i| remaining[i] && cyclic.contains(names[i]))
                .or_else(|| (0..names.len()).find(|&i| remaining[i]))
                .expect("a node remains"),
        };
        if !remaining[node] {
            continue;
        }
        order.push(Arc::<str>::from(names[node]));
        remaining[node] = false;
        left -= 1;
        for &neighbor in &adjacency[node] {
            if remaining[neighbor] {
                indegree[neighbor] -= 1;
                if indegree[neighbor] == 0 {
                    queue.push_back(neighbor);
                }
            }
        }
    }
    (order, cycles)
}

/// The edges that close a cycle, found by depth-first search in node order, and every edge
/// into a feedback port.
///
/// A node reads a back edge's frame from the previous tick, which is what lets a cyclic
/// graph run. An edge into a feedback port (`InputPortSpec::feedback`) is always a back edge,
/// in a cycle or not, and the search never follows it.
///
/// `adjacency` is each node's outgoing edges, in node order; `feedback` holds the feedback
/// ports as `(target node, target port)`.
pub fn find_back_edges(
    adjacency: &[(Arc<str>, Vec<Edge>)],
    feedback: &HashSet<(Arc<str>, Arc<str>)>,
) -> BTreeSet<EdgeKey> {
    let is_feedback =
        |edge: &Edge| feedback.contains(&(Arc::clone(&edge.target), Arc::clone(&edge.target_port)));
    let mut back: BTreeSet<EdgeKey> = adjacency
        .iter()
        .flat_map(|(_, edges)| edges)
        .filter(|e| is_feedback(e))
        .map(edge_key)
        .collect();

    let index_of: HashMap<&str, usize> = adjacency
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (&**id, i))
        .collect();
    let mut visited = vec![false; adjacency.len()];
    let mut in_stack = vec![false; adjacency.len()];

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        node: usize,
        adjacency: &[(Arc<str>, Vec<Edge>)],
        index_of: &HashMap<&str, usize>,
        is_feedback: &dyn Fn(&Edge) -> bool,
        visited: &mut [bool],
        in_stack: &mut [bool],
        back: &mut BTreeSet<EdgeKey>,
    ) {
        visited[node] = true;
        in_stack[node] = true;
        for edge in &adjacency[node].1 {
            if is_feedback(edge) {
                continue;
            }
            let Some(&target) = index_of.get(&*edge.target) else {
                continue;
            };
            if in_stack[target] {
                back.insert(edge_key(edge));
            } else if !visited[target] {
                dfs(
                    target,
                    adjacency,
                    index_of,
                    is_feedback,
                    visited,
                    in_stack,
                    back,
                );
            }
        }
        in_stack[node] = false;
    }

    for node in 0..adjacency.len() {
        if !visited[node] {
            dfs(
                node,
                adjacency,
                &index_of,
                &is_feedback,
                &mut visited,
                &mut in_stack,
                &mut back,
            );
        }
    }
    back
}
