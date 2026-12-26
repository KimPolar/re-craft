//! Insertion-ordered chunk batches for Java's chunk task dispatcher.
//!
//! This queue does not decide when a dispatcher command runs or when a batch
//! finishes. Its caller must supply the priority observed at command execution.

use std::collections::HashMap;

#[derive(Debug)]
struct Node<T> {
    previous: Option<u64>,
    next: Option<u64>,
    tasks: Vec<T>,
}

#[derive(Debug)]
struct Bucket<T> {
    nodes: HashMap<u64, Node<T>>,
    first: Option<u64>,
    last: Option<u64>,
}

impl<T> Default for Bucket<T> {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            first: None,
            last: None,
        }
    }
}

impl<T> Bucket<T> {
    fn push(&mut self, key: u64, task: T) {
        if let Some(node) = self.nodes.get_mut(&key) {
            node.tasks.push(task);
        } else {
            self.insert_new(key, vec![task]);
        }
    }

    fn append(&mut self, key: u64, mut tasks: Vec<T>) {
        debug_assert!(!tasks.is_empty());
        if let Some(node) = self.nodes.get_mut(&key) {
            node.tasks.append(&mut tasks);
            return;
        }
        self.insert_new(key, tasks);
    }

    fn insert_new(&mut self, key: u64, tasks: Vec<T>) {
        if let Some(last) = self.last {
            self.nodes.get_mut(&last).expect("last queued chunk").next = Some(key);
        } else {
            self.first = Some(key);
        }
        self.nodes.insert(
            key,
            Node {
                previous: self.last,
                next: None,
                tasks,
            },
        );
        self.last = Some(key);
    }

    fn remove(&mut self, key: u64) -> Option<Vec<T>> {
        let node = self.nodes.remove(&key)?;
        if let Some(previous) = node.previous {
            self.nodes
                .get_mut(&previous)
                .expect("previous queued chunk")
                .next = node.next;
        } else {
            self.first = node.next;
        }
        if let Some(next) = node.next {
            self.nodes
                .get_mut(&next)
                .expect("next queued chunk")
                .previous = node.previous;
        } else {
            self.last = node.previous;
        }
        Some(node.tasks)
    }
}

/// One priority-ordered chunk and all tasks that arrived before it was popped.
#[derive(Debug, PartialEq, Eq)]
pub struct ChunkTasks<T> {
    pub priority: usize,
    pub key: u64,
    pub tasks: Vec<T>,
}

/// Java-style ordered chunk batches, with expected constant-time insertion,
/// removal and reprioritization within a priority bucket.
#[derive(Debug)]
pub struct ChunkTaskPriorityQueue<T> {
    buckets: Vec<Bucket<T>>,
    top: usize,
}

impl<T> ChunkTaskPriorityQueue<T> {
    pub fn new(priority_levels: usize) -> Self {
        assert!(priority_levels > 0);
        Self {
            buckets: (0..priority_levels).map(|_| Bucket::default()).collect(),
            top: priority_levels,
        }
    }

    pub fn has_work(&self) -> bool {
        self.top < self.buckets.len()
    }

    /// Append to the existing chunk batch without moving its FIFO position.
    /// Returns the task unchanged when the priority is out of range.
    pub fn submit(&mut self, key: u64, priority: usize, task: T) -> Result<(), T> {
        let Some(bucket) = self.buckets.get_mut(priority) else {
            return Err(task);
        };
        bucket.push(key, task);
        self.top = self.top.min(priority);
        Ok(())
    }

    /// Move a chunk's existing batch to the end of the destination bucket,
    /// or append it to an existing destination batch. Java ignores an old
    /// priority beyond the queue; an invalid destination is rejected without
    /// modifying the queue when there is a batch to move.
    pub fn resort(&mut self, key: u64, old: usize, new: usize) -> Result<(), ()> {
        if old >= self.buckets.len() || !self.buckets[old].nodes.contains_key(&key) {
            return Ok(());
        }
        if new >= self.buckets.len() {
            return Err(());
        }
        let tasks = self.buckets[old].remove(key).expect("queued chunk");
        self.advance_top();
        self.buckets[new].append(key, tasks);
        self.top = self.top.min(new);
        Ok(())
    }

    /// Clear all queued batches for this chunk if requested. Without `clear`,
    /// nonempty task lists stay in place, matching Java's release operation.
    pub fn release(&mut self, key: u64, clear: bool) {
        if clear {
            for bucket in &mut self.buckets {
                bucket.remove(key);
            }
            self.advance_top();
        }
    }

    pub fn pop(&mut self) -> Option<ChunkTasks<T>> {
        if !self.has_work() {
            return None;
        }
        let priority = self.top;
        let key = self.buckets[priority].first.expect("nonempty top bucket");
        let tasks = self.buckets[priority]
            .remove(key)
            .expect("first queued chunk");
        self.advance_top();
        Some(ChunkTasks {
            priority,
            key,
            tasks,
        })
    }

    /// Inspect pending batches in the order they would be popped, without
    /// changing the queue or exposing the link structure.
    pub fn iter(&self) -> impl Iterator<Item = (usize, u64, &[T])> {
        self.buckets
            .iter()
            .enumerate()
            .flat_map(|(priority, bucket)| {
                std::iter::successors(bucket.first, move |key| bucket.nodes[key].next)
                    .map(move |key| (priority, key, bucket.nodes[&key].tasks.as_slice()))
            })
    }

    fn advance_top(&mut self) {
        while self.top < self.buckets.len() && self.buckets[self.top].first.is_none() {
            self.top += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_moves_and_clears_without_losing_fifo_order() {
        let mut queue = ChunkTaskPriorityQueue::new(4);
        for (key, priority, task) in [(1, 2, 10), (2, 2, 20), (1, 2, 11), (1, 1, 12)] {
            queue.submit(key, priority, task).unwrap();
        }
        queue.resort(1, 2, 1).unwrap();
        queue.release(2, false);
        assert_eq!(
            queue.pop(),
            Some(ChunkTasks {
                priority: 1,
                key: 1,
                tasks: vec![12, 10, 11]
            })
        );
        assert_eq!(
            queue.pop(),
            Some(ChunkTasks {
                priority: 2,
                key: 2,
                tasks: vec![20]
            })
        );
        assert!(!queue.has_work());
    }

    #[test]
    fn same_level_reprioritization_moves_chunk_to_end() {
        let mut queue = ChunkTaskPriorityQueue::new(2);
        queue.submit(1, 0, 1).unwrap();
        queue.submit(2, 0, 2).unwrap();
        queue.resort(1, 0, 0).unwrap();
        assert_eq!(queue.pop().unwrap().key, 2);
        queue.release(1, true);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn rejects_invalid_destination_without_losing_tasks() {
        let mut queue = ChunkTaskPriorityQueue::new(2);
        assert_eq!(queue.submit(1, 2, 7), Err(7));
        queue.submit(1, 0, 8).unwrap();
        assert!(queue.resort(1, 0, 2).is_err());
        assert!(queue.resort(1, 2, 0).is_ok());
        assert_eq!(queue.pop().unwrap().tasks, vec![8]);
    }
}
