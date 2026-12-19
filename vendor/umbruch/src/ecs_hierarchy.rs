//! Ordered trees backed by Specs components. A root has no [`Child`] component.

use std::marker::PhantomData;

use specs::{Component, DenseVecStorage, Entity, ReadStorage, World, WorldExt, WriteStorage};

/// The CSS box relationship used during construction.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BoxHierarchy;

pub type Parent = ParentLinks<BoxHierarchy>;
pub type Child = ChildLinks<BoxHierarchy>;
pub type Hierarchy<'world> = ReadHierarchy<'world, BoxHierarchy>;
pub type HierarchyMut<'world> = WriteHierarchy<'world, BoxHierarchy>;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct ParentLinks<Relation> {
    first: Option<Entity>,
    last: Option<Entity>,
    child_count: u32,
    relation: PhantomData<Relation>,
}

impl<Relation: Send + Sync + 'static> Component for ParentLinks<Relation> {
    type Storage = DenseVecStorage<Self>;
}

impl<Relation> Default for ParentLinks<Relation> {
    fn default() -> Self {
        Self {
            first: None,
            last: None,
            child_count: 0,
            relation: PhantomData,
        }
    }
}

impl<Relation> ParentLinks<Relation> {
    pub fn child_count(self) -> usize {
        self.child_count as usize
    }

    pub fn first_child(self) -> Option<Entity> {
        self.first
    }
    pub fn last_child(self) -> Option<Entity> {
        self.last
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct ChildLinks<Relation> {
    parent: Entity,
    previous: Option<Entity>,
    next: Option<Entity>,
    relation: PhantomData<Relation>,
}

impl<Relation: Send + Sync + 'static> Component for ChildLinks<Relation> {
    type Storage = DenseVecStorage<Self>;
}

impl<Relation> ChildLinks<Relation> {
    pub fn parent(self) -> Entity {
        self.parent
    }
    pub fn previous_sibling(self) -> Option<Entity> {
        self.previous
    }
    pub fn next_sibling(self) -> Option<Entity> {
        self.next
    }
}

pub fn register(world: &mut World) {
    register_relation::<BoxHierarchy>(world);
}

/// Registers an independent set of links, allowing an entity to belong to multiple hierarchies.
pub fn register_relation<Relation: Send + Sync + 'static>(world: &mut World) {
    world.register::<ParentLinks<Relation>>();
    world.register::<ChildLinks<Relation>>();
}

pub struct ReadHierarchy<'world, Relation: Send + Sync + 'static> {
    parents: ReadStorage<'world, ParentLinks<Relation>>,
    children: ReadStorage<'world, ChildLinks<Relation>>,
}

impl<'world, Relation: Copy + Send + Sync + 'static> ReadHierarchy<'world, Relation> {
    pub fn fetch(world: &'world World) -> Self {
        Self {
            parents: world.read_storage(),
            children: world.read_storage(),
        }
    }

    pub fn parent(&self, entity: Entity) -> Option<ParentLinks<Relation>> {
        self.parents.get(entity).copied()
    }
    pub fn child(&self, entity: Entity) -> Option<ChildLinks<Relation>> {
        self.children.get(entity).copied()
    }

    pub fn children(&self, parent: Entity) -> impl Iterator<Item = Entity> + '_ {
        std::iter::successors(
            self.parent(parent).and_then(ParentLinks::first_child),
            |&entity| self.child(entity).and_then(ChildLinks::next_sibling),
        )
    }
}

/// Updates both ends of each sibling link. Detach linked entities and their children
/// before deleting them from the world.
pub struct WriteHierarchy<'world, Relation: Send + Sync + 'static> {
    parents: WriteStorage<'world, ParentLinks<Relation>>,
    children: WriteStorage<'world, ChildLinks<Relation>>,
}

impl<'world, Relation: Copy + Send + Sync + 'static> WriteHierarchy<'world, Relation> {
    pub fn fetch(world: &'world World) -> Self {
        Self {
            parents: world.write_storage(),
            children: world.write_storage(),
        }
    }

    pub fn parent(&self, entity: Entity) -> Option<ParentLinks<Relation>> {
        self.parents.get(entity).copied()
    }
    pub fn child(&self, entity: Entity) -> Option<ChildLinks<Relation>> {
        self.children.get(entity).copied()
    }

    pub fn children(&self, parent: Entity) -> impl Iterator<Item = Entity> + '_ {
        std::iter::successors(
            self.parent(parent).and_then(ParentLinks::first_child),
            |&entity| self.child(entity).and_then(ChildLinks::next_sibling),
        )
    }

    /// Removes every link in this relationship.
    pub fn clear(&mut self) {
        self.children.clear();
        self.parents.clear();
    }

    /// Detaches all children while keeping the parent record.
    pub fn clear_children(&mut self, parent: Entity) {
        while let Some(child) = self.parent(parent).and_then(ParentLinks::first_child) {
            self.detach(child);
        }
    }

    /// Records a parent that may have no children.
    pub fn ensure_parent(&mut self, entity: Entity) {
        self.parents
            .entry(entity)
            .unwrap()
            .or_insert_with(ParentLinks::default);
    }

    /// Appends a detached entity as the last child of `parent`.
    pub fn append_child(&mut self, parent: Entity, child: Entity) {
        self.ensure_parent(parent);
        let previous = self.parents.get(parent).unwrap().last;
        self.insert(
            child,
            ChildLinks {
                parent,
                previous,
                next: None,
                relation: PhantomData,
            },
        );
    }

    /// Inserts a detached entity immediately before a linked sibling.
    pub fn insert_before(&mut self, sibling: Entity, child: Entity) {
        let links = self
            .child(sibling)
            .expect("sibling must belong to a parent");
        self.insert(
            child,
            ChildLinks {
                next: Some(sibling),
                ..links
            },
        );
    }

    fn insert(&mut self, entity: Entity, links: ChildLinks<Relation>) {
        assert!(
            self.child(entity).is_none(),
            "child must be detached before insertion"
        );
        let ancestors = std::iter::successors(Some(links.parent), |&node| {
            self.child(node).map(ChildLinks::parent)
        });
        assert!(
            !ancestors.into_iter().any(|ancestor| ancestor == entity),
            "hierarchy cycle"
        );
        self.children.insert(entity, links).unwrap();
        let parent = self.parents.get_mut(links.parent).unwrap();
        parent.child_count += 1;
        match links.previous {
            Some(previous) => self.children.get_mut(previous).unwrap().next = Some(entity),
            None => parent.first = Some(entity),
        }
        match links.next {
            Some(next) => self.children.get_mut(next).unwrap().previous = Some(entity),
            None => parent.last = Some(entity),
        }
    }

    /// Removes an entity from its parent's child list, preserving its own subtree.
    pub fn detach(&mut self, entity: Entity) -> Option<ChildLinks<Relation>> {
        let links = self.children.remove(entity)?;
        let parent = self.parents.get_mut(links.parent).unwrap();
        parent.child_count -= 1;
        match links.previous {
            Some(previous) => self.children.get_mut(previous).unwrap().next = links.next,
            None => parent.first = links.next,
        }
        match links.next {
            Some(next) => self.children.get_mut(next).unwrap().previous = links.previous,
            None => parent.last = links.previous,
        }
        Some(links)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use specs::Builder;

    #[test]
    fn relationships_can_give_one_entity_different_parents() {
        #[derive(Copy, Clone)]
        struct Layout;

        let mut world = World::new();
        register(&mut world);
        register_relation::<Layout>(&mut world);
        let source = world.create_entity().build();
        let layout = world.create_entity().build();
        let child = world.create_entity().build();

        HierarchyMut::fetch(&world).append_child(source, child);
        let mut layout_links = WriteHierarchy::<Layout>::fetch(&world);
        layout_links.append_child(layout, child);
        assert_eq!(layout_links.child(child).unwrap().parent(), layout);
        assert_eq!(
            Hierarchy::fetch(&world).child(child).unwrap().parent(),
            source
        );

        layout_links.clear_children(layout);
        assert!(layout_links.parent(layout).is_some());
        assert_eq!(layout_links.children(layout).count(), 0);
        assert_eq!(Hierarchy::fetch(&world).children(source).count(), 1);
    }

    #[test]
    fn insertion_and_detachment_keep_both_sibling_links() {
        let mut world = World::new();
        register(&mut world);
        let root = world.create_entity().build();
        let other_root = world.create_entity().build();
        let first = world.create_entity().build();
        let middle = world.create_entity().build();
        let last = world.create_entity().build();
        let grandchild = world.create_entity().build();

        {
            let mut hierarchy = HierarchyMut::fetch(&world);
            hierarchy.append_child(root, first);
            hierarchy.append_child(root, last);
            hierarchy.insert_before(last, middle);
            hierarchy.append_child(middle, grandchild);
            assert_eq!(
                hierarchy.children(root).collect::<Vec<_>>(),
                [first, middle, last]
            );
            let links = hierarchy.detach(middle).unwrap();
            assert_eq!(links.parent(), root);
            assert_eq!(links.previous_sibling(), Some(first));
            assert_eq!(links.next_sibling(), Some(last));

            hierarchy.append_child(other_root, middle);
            hierarchy.detach(first).unwrap();
        }

        let hierarchy = Hierarchy::fetch(&world);
        assert_eq!(hierarchy.children(root).collect::<Vec<_>>(), [last]);
        assert_eq!(hierarchy.parent(root).unwrap().last_child(), Some(last));
        assert_eq!(hierarchy.parent(root).unwrap().child_count(), 1);
        assert_eq!(hierarchy.child(last).unwrap().previous_sibling(), None);
        assert_eq!(hierarchy.child(last).unwrap().next_sibling(), None);
        assert!(hierarchy.child(first).is_none());
        assert_eq!(hierarchy.children(other_root).collect::<Vec<_>>(), [middle]);
        assert_eq!(hierarchy.child(grandchild).unwrap().parent(), middle);
    }
}
