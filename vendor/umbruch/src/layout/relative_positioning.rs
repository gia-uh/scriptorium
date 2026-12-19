use specs::{Entities, Join, ReadStorage, System, WriteStorage};

use super::components::{ContainingBlock, Position, ZIndex};

pub struct RelativePositioningSystem;

impl<'world> System<'world> for RelativePositioningSystem {
    type SystemData = (
        Entities<'world>,
        ReadStorage<'world, ContainingBlock>,
        WriteStorage<'world, Position>,
    );

    fn run(&mut self, (entities, blocks, mut positions): Self::SystemData) {
        for (entity, block) in (&entities, &blocks).join() {
            debug_assert!(
                !blocks.contains(block.entity),
                "containing block must already be placed"
            );
            let origin = *positions
                .get(block.entity)
                .expect("The containing block has no position.");
            let position = positions
                .get_mut(entity)
                .expect("The child entity has no position.");

            position.x += origin.x;
            position.y += origin.y;
            position.z = ZIndex(origin.z.0 + 1);
            position.page = origin.page;
        }
    }
}
