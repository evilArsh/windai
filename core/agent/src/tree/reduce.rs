use super::{
    JobId, NodeId, Phase, Tree,
    event::{Effect, Event, TreeEvent},
};
use wind_ai::Content;

impl Tree {
    pub fn reduce(&mut self, event: Event) -> Vec<Effect> {
        let before = self.is_quiescent();
        let mut effects = self.reduce_inner(event);

        if !before
            && self.is_quiescent()
            && let Some(root) = self.root()
        {
            effects.push(Effect::Publish(TreeEvent::Sealed { root }));
        }

        effects
    }
    fn reduce_inner(&mut self, event: Event) -> Vec<Effect> {
        if !event.bypasses_entry_absorption()
            && let Some(node) = event.node()
            && self.phase(node).is_some_and(Phase::is_terminal)
            && !event.reopens()
        {
            return Vec::new();
        }
        match event {
            Event::Spawn {
                parent,
                input,
                detached,
                kind,
            } => {
                let Some(child_id) =
                    self.insert_node(parent, kind, Phase::Running, Some(input), None, detached)
                else {
                    return Vec::new();
                };
                let job = self.next_job_id();
                self.set_job(child_id, Some(job));
                vec![
                    Effect::Publish(TreeEvent::NodeCreated {
                        node: child_id,
                        parent,
                    }),
                    Effect::Launch { node: child_id },
                ]
            } //
              // Event::Enqueue { node, input } => {
              //     self.push_pending(node, input);
              //     let Some(phase) = self.phase(node) else {
              //         log::warn!("[tree] enqueue for unknown node ignored: {node}");
              //         return Vec::new();
              //     };
              //     if phase.is_terminal() {
              //         let job = self.next_job_id();
              //         self.set_job(node, Some(job));
              //         self.set_phase(node, Phase::Running);
              //         return vec![
              //             Effect::Publish(TreeEvent::PhaseChanged {
              //                 node,
              //                 to: Phase::Running,
              //             }),
              //             Effect::Launch { node, job },
              //         ];
              //     }
              //     Vec::new()
              // }
              // Event::Completed { node, job, result } => {
              //     if !self.accepts_job_report(node, job) {
              //         return Vec::new();
              //     }
              //     self.clear_result(node);
              //     self.push_result(node, result);
              //     self.finish_terminal(node, Phase::Done)
              // }
              // Event::Failed { node, job, error } => {
              //     if !self.accepts_job_report(node, job) {
              //         return Vec::new();
              //     }
              //     self.clear_result(node);
              //     self.push_result(node, vec![Content::new_text(error)]);
              //     self.finish_terminal(node, Phase::Failed)
              // }
              // Event::Spawned { node, job, input } => {
              //     if !self.accepts_job_report(node, job) {
              //         return Vec::new();
              //     }
              //     self.set_job(node, None);
              //     let mut effects = Vec::new();
              //     for request in input {
              //         effects.extend(self.reduce_inner(Event::Spawn {
              //             node: request.id,
              //             parent: Some(node),
              //             input: request.spec,
              //             detached: request.detached,
              //         }));
              //     }
              //     if self.barrier_children(node).is_empty() {
              //         let job = self.next_job_id();
              //         self.set_job(node, Some(job));
              //         self.set_phase(node, Phase::Running);
              //         effects.push(Effect::Persist { node });
              //         effects.push(Effect::Publish(TreeEvent::PhaseChanged {
              //             node,
              //             to: Phase::Running,
              //             detail: None,
              //         }));
              //         effects.push(Effect::Launch {
              //             node,
              //             job,
              //             input: Input::Children,
              //         });
              //     } else {
              //         self.set_phase(node, Phase::WaitingChildren);
              //         effects.push(Effect::Persist { node });
              //         effects.push(Effect::Publish(TreeEvent::PhaseChanged {
              //             node,
              //             to: Phase::WaitingChildren,
              //             detail: None,
              //         }));
              //     }
              //     effects
              // }
              // Event::Suspended {
              //     node,
              //     job,
              //     external_wait_id,
              // } => {
              //     if !self.accepts_job_report(node, job) {
              //         return Vec::new();
              //     }
              //     self.set_job(node, None);
              //     self.set_phase(node, Phase::Suspended);
              //     vec![Effect::Publish(TreeEvent::PhaseChanged {
              //         node,
              //         to: Phase::Suspended,
              //     })]
              // }
              // Event::Resume { node } => {
              //     if !matches!(self.phase(node), Some(Phase::Suspended)) {
              //         return Vec::new();
              //     }
              //     let job = self.next_job_id();
              //     self.set_job(node, Some(job));
              //     self.set_phase(node, Phase::Running);
              //     vec![
              //         Effect::Publish(TreeEvent::PhaseChanged {
              //             node,
              //             to: Phase::Running,
              //         }),
              //         Effect::Launch { node, job },
              //     ]
              // }
              // Event::CancelRequest { node } => {
              //     if self.phase(node).is_none_or(Phase::is_terminal) {
              //         return Vec::new();
              //     }
              //     let mut effects = Vec::new();
              //     for id in self.subtree_post_order(root) {
              //         self.clear_pending(id);
              //         if self.phase(id).is_some_and(Phase::is_terminal) {
              //             continue;
              //         }
              //         let job = self.job_of(id);
              //         self.set_job(id, None);
              //         self.set_phase(id, Phase::Cancelled);
              //         self.clear_pending(id);
              //         self.clear_result(id);
              //         effects.push(Effect::Publish(TreeEvent::PhaseChanged {
              //             node: id,
              //             to: Phase::Cancelled,
              //         }));
              //         if let Some(job) = job {
              //             effects.push(Effect::Stop { node: id, job });
              //         }
              //     }
              //     effects.extend(self.reenter_parent_if_ready(root));
              //     effects
              // }
              // Event::Aborted { node, job } => {
              //     if self.job_of(node) != Some(job) {
              //         return Vec::new();
              //     }
              //     self.clear_pending(node);
              //     self.clear_result(node);
              //     self.finish_terminal(node, Phase::Aborted)
              // }
              // Event::Recovered { node } => {
              //     let disposition = match self.phase(node) {
              //         Some(Phase::Running) if self.job_of(node).is_none() => Some(Phase::Aborted),
              //         _ => None,
              //     };
              //     match disposition {
              //         Some(phase) => self.finish_terminal(node, phase),
              //         None => {
              //             let mut effects = self.reenter_parent_if_ready(node);
              //             if self.phase(node).is_some_and(Phase::is_terminal) {
              //                 effects.extend(self.drain_pending(node));
              //                 // if self.node(node).is_some_and(|current| !current.delivered) {
              //                 //     effects.push(Effect::Deliver { node });
              //                 // }
              //             }
              //             effects
              //         }
              //     }
              // }
        }
    }

    // todo
    fn finish_terminal(&mut self, node: NodeId, phase: Phase) -> Vec<Effect> {
        self.set_job(node, None);
        self.set_phase(node, phase);
        let mut effects = vec![Effect::Publish(TreeEvent::PhaseChanged { node, to: phase })];
        effects.extend(self.reenter_parent_if_ready(node));
        effects.extend(self.drain_pending(node));
        effects
    }

    fn accepts_job_report(&self, node: NodeId, job: JobId) -> bool {
        self.job_of(node) == Some(job) && matches!(self.phase(node), Some(Phase::Running))
    }

    // todo
    fn drain_pending(&mut self, node: NodeId) -> Vec<Effect> {
        let specs = self.take_pending(node);
        if specs.is_empty() {
            return Vec::new();
        }
        let job = self.next_job_id();
        self.set_job(node, Some(job));
        self.set_phase(node, Phase::Running);
        vec![
            Effect::Publish(TreeEvent::PhaseChanged {
                node,
                to: Phase::Running,
            }),
            Effect::Launch { node, job },
        ]
    }

    fn reenter_parent_if_ready(&mut self, child: NodeId) -> Vec<Effect> {
        let Some(parent) = self.node(child).and_then(|node| node.parent) else {
            return Vec::new();
        };
        if !matches!(self.phase(parent), Some(Phase::Awaiting)) {
            return Vec::new();
        }
        if !self.all_children_terminal(parent) {
            return Vec::new();
        }
        let job = self.next_job_id();
        self.set_job(parent, Some(job));
        self.set_phase(parent, Phase::Running);
        vec![
            Effect::Publish(TreeEvent::PhaseChanged {
                node: parent,
                to: Phase::Running,
            }),
            Effect::Launch { node: parent, job },
        ]
    }
}
