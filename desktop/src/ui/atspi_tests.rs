//! What a Linux screen reader is told through AT-SPI, by the adapter the app links.
use accesskit::{ActionHandler, ActionRequest, Node, NodeId, Role, Tree, TreeId, TreeUpdate};
use accesskit_atspi_common::{
    Adapter, AdapterCallback, AppContext, Event, InterfaceSet, NodeId as Id, PlatformNode, State,
    WindowBounds,
};

struct Silent;

impl AdapterCallback for Silent {
    fn register_interfaces(&self, _: &Adapter, _: Id, _: InterfaceSet) {}
    fn unregister_interfaces(&self, _: &Adapter, _: Id, _: InterfaceSet) {}
    fn emit_event(&self, _: &Adapter, _: Event) {}
}

impl ActionHandler for Silent {
    fn do_action(&mut self, _: ActionRequest) {}
}

/// Runs `check` on each node, all children of one window.
fn told(nodes: Vec<Node>, check: impl Fn(usize, &PlatformNode)) {
    let ids: Vec<_> = (1..=nodes.len() as u64).map(NodeId).collect();
    let mut window = Node::new(Role::Window);
    window.set_children(ids.clone());
    let mut all = vec![(NodeId(0), window)];
    all.extend(ids.into_iter().zip(nodes));
    let context = AppContext::new(None);
    let adapter = Adapter::new(
        &context,
        Silent,
        TreeUpdate {
            nodes: all,
            tree: Some(Tree::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        },
        true,
        WindowBounds::default(),
        Silent,
    );
    let root = adapter.platform_node(adapter.root_id());
    let count = root.child_count().expect("the window is there");
    for index in 0..count as usize {
        let id = root.child_at_index(index).unwrap().expect("a child");
        check(index, &adapter.platform_node(id));
    }
    assert!(count > 0);
}

#[test]
fn a_disabled_control_is_not_enabled() {
    let roles = [
        Role::Button,
        Role::MenuItem,
        Role::Tab,
        Role::CheckBox,
        Role::TextInput,
    ];
    for disabled in [false, true] {
        let nodes = roles.map(|role| {
            let mut node = Node::new(role);
            node.set_label("Save");
            if disabled {
                node.set_disabled();
            }
            node
        });
        told(nodes.into(), |index, node| {
            for state in [State::Enabled, State::Sensitive] {
                assert_eq!(
                    node.state().contains(state),
                    !disabled,
                    "{:?} {state:?}",
                    roles[index]
                );
            }
        });
    }
}

#[test]
fn a_text_field_tells_read_only_and_disabled_apart() {
    let cases = [(false, false), (true, false), (false, true), (true, true)];
    let nodes = cases.map(|(read_only, disabled)| {
        let mut node = Node::new(Role::TextInput);
        node.set_label("Name");
        if read_only {
            node.set_read_only();
        }
        if disabled {
            node.set_disabled();
        }
        node
    });
    told(nodes.into(), |index, node| {
        let (read_only, disabled) = cases[index];
        for (state, expected) in [
            (State::Editable, !read_only && !disabled),
            (State::ReadOnly, read_only),
            (State::Enabled, !disabled),
            (State::Sensitive, !disabled),
        ] {
            assert_eq!(
                node.state().contains(state),
                expected,
                "{state:?} when read-only: {read_only}, disabled: {disabled}"
            );
        }
    });
}

#[test]
fn a_heading_says_its_level() {
    let nodes = [0, 2].map(|level| {
        let mut node = Node::new(Role::Heading);
        node.set_label("Chapter");
        node.set_level(level);
        node
    });
    told(nodes.into(), |index, node| {
        let attributes = node.attributes().unwrap();
        assert_eq!(
            attributes.get("level").map(String::as_str),
            Some(["1", "3"][index])
        );
    });
}
