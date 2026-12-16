//! Delivers accessibility trees to assistive technologies, through AccessKit.
//!
//! The adapters live on the event loop's thread, next to the windows. The trees
//! are built where the user interfaces are, in the instance's loop, and sent to
//! the adapters as [`Control::A11yTree`] whenever a window's content, focus or
//! title may have changed.

use crate::Control;
use crate::futures::futures::channel::mpsc;

use std::collections::{HashMap, HashSet};

use iced_accessibility::accesskit::{
    ActivationHandler, Node, NodeId, Role, Tree, TreeId, TreeUpdate,
};
use iced_accessibility::{A11yId, A11yNode, A11yTree};
use iced_runtime::UserInterface;
use iced_runtime::core;
use iced_runtime::core::mouse;
use iced_runtime::core::widget::operation::{self, Operation, Outcome};

pub struct WinitActivationHandler {
    pub proxy: mpsc::UnboundedSender<Control>,
    /// AccessKit calls the handlers on its own thread, so the event loop has to
    /// be woken up to notice what they send.
    pub waker: winit::event_loop::EventLoopProxy,
    /// The root node of the window's tree.
    pub root: u64,
}

impl ActivationHandler for WinitActivationHandler {
    fn request_initial_tree(
        &mut self,
    ) -> Option<iced_accessibility::accesskit::TreeUpdate> {
        let _ = self
            .proxy
            .unbounded_send(Control::AccessibilityEnabled(true));
        self.waker.wake_up();

        // The real tree follows as soon as the event loop has handled the above.
        let root = NodeId(self.root);
        Some(TreeUpdate {
            tree_id: TreeId::ROOT,
            nodes: vec![(root, Node::new(Role::Window))],
            tree: Some(Tree::new(root)),
            focus: root,
        })
    }
}

pub struct WinitActionHandler {
    pub id: core::window::Id,
    pub proxy: mpsc::UnboundedSender<Control>,
    pub waker: winit::event_loop::EventLoopProxy,
}

impl iced_accessibility::accesskit::ActionHandler for WinitActionHandler {
    fn do_action(
        &mut self,
        request: iced_accessibility::accesskit::ActionRequest,
    ) {
        let _ = self
            .proxy
            .unbounded_send(Control::Accessibility(self.id, request));
        self.waker.wake_up();
    }
}

pub struct WinitDeactivationHandler {
    pub proxy: mpsc::UnboundedSender<Control>,
    pub waker: winit::event_loop::EventLoopProxy,
}

impl iced_accessibility::accesskit::DeactivationHandler
    for WinitDeactivationHandler
{
    fn deactivate_accessibility(&mut self) {
        let _ = self
            .proxy
            .unbounded_send(Control::AccessibilityEnabled(false));
        self.waker.wake_up();
    }
}

/// Builds the whole accessibility tree of a window.
pub(crate) fn window_tree<Message, Theme, Renderer>(
    interface: &mut UserInterface<'_, Message, Theme, Renderer>,
    renderer: &Renderer,
    cursor: mouse::Cursor,
    title: &str,
    root: u64,
) -> TreeUpdate
where
    Renderer: core::Renderer,
{
    let mut node = Node::new(Role::Window);
    if !title.is_empty() {
        node.set_label(title);
    }
    let tree = A11yTree::node_with_child_tree(
        A11yNode::new(node, root),
        interface.a11y_nodes(cursor),
    );

    let mut find_focused = operation::focusable::find_focused();
    interface.operate(renderer, &mut operation::black_box(&mut find_focused));
    let focus = match find_focused.finish() {
        Outcome::Some(id) => {
            // Custom ids are equal by name, but their numbers may differ: the
            // focus has to be the number that's in the tree.
            let id = A11yId::Widget(id);
            tree.children()
                .iter()
                .find(|node| core::id::IdEq::eq(node.id(), &id))
                .map(|node| NodeId::from(node.id().clone()))
        }
        _ => None,
    };

    let root = NodeId(root);
    let nodes = well_formed(root, tree.into());
    let focus = focus
        .filter(|focus| nodes.iter().any(|(id, _)| id == focus))
        .unwrap_or(root);

    TreeUpdate {
        tree_id: TreeId::ROOT,
        nodes,
        tree: Some(Tree::new(root)),
        focus,
    }
}

/// Moves the keyboard focus to the widget with the given node, as asked by an
/// assistive technology.
pub(crate) fn focus<Message, Theme, Renderer>(
    interface: &mut UserInterface<'_, Message, Theme, Renderer>,
    renderer: &Renderer,
    cursor: mouse::Cursor,
    target: NodeId,
) where
    Renderer: core::Renderer,
{
    let tree = interface.a11y_nodes(cursor);
    let widget = tree.root().iter().chain(tree.children()).find_map(|node| {
        match node.id() {
            A11yId::Widget(id) if NodeId::from(node.id().clone()) == target => {
                Some(id.clone())
            }
            _ => None,
        }
    });

    if let Some(id) = widget {
        interface.operate(renderer, &mut operation::focusable::focus(id));
    }
}

/// Keeps the nodes that can be reached from `root`, each of them once.
///
/// AccessKit panics when a node has two parents, is its own ancestor or isn't
/// there. Widgets can cause all three, for example by sharing an id.
fn well_formed(
    root: NodeId,
    nodes: Vec<(NodeId, Node)>,
) -> Vec<(NodeId, Node)> {
    let mut by_id: HashMap<NodeId, Node> = HashMap::with_capacity(nodes.len());
    for (id, node) in nodes {
        let _ = by_id.entry(id).or_insert(node);
    }

    let mut seen = HashSet::from([root]);
    let mut queue = vec![root];
    let mut result = Vec::with_capacity(by_id.len());

    while let Some(id) = queue.pop() {
        let Some(mut node) = by_id.remove(&id) else {
            continue;
        };
        let children: Vec<_> = node
            .children()
            .iter()
            .copied()
            .filter(|child| by_id.contains_key(child) && seen.insert(*child))
            .collect();
        queue.extend(&children);
        node.set_children(children);
        result.push((id, node));
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u64, children: &[u64]) -> (NodeId, Node) {
        let mut node = Node::new(Role::GenericContainer);
        node.set_children(
            children.iter().copied().map(NodeId).collect::<Vec<_>>(),
        );
        (NodeId(id), node)
    }

    fn shape(nodes: Vec<(NodeId, Node)>) -> Vec<(u64, Vec<u64>)> {
        let mut shape: Vec<_> = nodes
            .iter()
            .map(|(id, node)| {
                (id.0, node.children().iter().map(|child| child.0).collect())
            })
            .collect();
        shape.sort();
        shape
    }

    #[test]
    fn a_good_tree_is_kept() {
        let nodes =
            vec![node(1, &[2, 3]), node(2, &[4]), node(3, &[]), node(4, &[])];

        assert_eq!(
            shape(well_formed(NodeId(1), nodes)),
            vec![(1, vec![2, 3]), (2, vec![4]), (3, vec![]), (4, vec![])]
        );
    }

    #[test]
    fn shared_missing_and_circular_children_are_dropped() {
        let nodes = vec![
            node(1, &[2, 3, 2]),
            node(2, &[4, 9]),
            node(3, &[4, 1]),
            node(4, &[4]),
            node(4, &[]),
            node(5, &[]),
        ];

        let shape = shape(well_formed(NodeId(1), nodes));
        let children: Vec<_> =
            shape.iter().flat_map(|(_, children)| children).collect();

        assert_eq!(shape.len(), 4);
        assert_eq!(children.len(), 3);
        assert!(!children.contains(&&1) && !children.contains(&&9));
    }
}
