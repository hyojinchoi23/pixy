use std::collections::HashSet;

use super::*;

use crate::terminal_image::{delete_all_kitty_images, delete_kitty_image};

impl AltScreen {
    pub(super) fn delete_kitty_images(&self) -> String {
        if self.image_protocol == Some(ImageProtocol::Kitty) {
            delete_all_kitty_images()
        } else {
            String::new()
        }
    }

    pub(super) fn prepare_kitty_screen(
        &mut self,
        core: &TuiCore,
        screen: &[String],
    ) -> (Vec<String>, String) {
        let mut visible_image_ids: HashSet<u64> = HashSet::new();
        let mut lines = Vec::with_capacity(screen.len());
        {
            let images = core.env.images.borrow();
            for line in screen {
                let Some(placement) = images.get_kitty_image_placement(line) else {
                    lines.push(line.clone());
                    continue;
                };
                visible_image_ids.insert(placement.image_id);

                let cached_position = self
                    .uploaded_kitty_images
                    .iter()
                    .position(|(image_id, _)| *image_id == placement.image_id);
                let cached_generation = cached_position.map(|position| {
                    self.uploaded_kitty_images[position]
                        .1
                        .transmission_generation
                });
                if let Some(position) = cached_position {
                    self.uploaded_kitty_images.remove(position);
                }
                self.uploaded_kitty_images.push((
                    placement.image_id,
                    CachedKittyImage {
                        transmission_generation: placement.transmission_generation,
                        transmission_bytes: placement.transmission_bytes,
                        estimated_decoded_bytes: placement.estimated_decoded_bytes,
                    },
                ));

                lines.push(
                    if cached_generation == Some(placement.transmission_generation) {
                        placement.replacement_line
                    } else {
                        line.clone()
                    },
                );
            }
        }

        let mut cached_offscreen_image_count = 0usize;
        let mut cached_offscreen_transmission_bytes = 0.0;
        let mut cached_offscreen_decoded_bytes = 0.0;
        for (image_id, cached_image) in &self.uploaded_kitty_images {
            if visible_image_ids.contains(image_id) {
                continue;
            }
            cached_offscreen_image_count += 1;
            cached_offscreen_transmission_bytes += cached_image.transmission_bytes;
            cached_offscreen_decoded_bytes += cached_image.estimated_decoded_bytes;
        }

        let mut evicted_image_deletion = String::new();
        let order: Vec<u64> = self
            .uploaded_kitty_images
            .iter()
            .map(|(image_id, _)| *image_id)
            .collect();
        for image_id in order {
            if cached_offscreen_image_count <= MAX_CACHED_OFFSCREEN_KITTY_IMAGES
                && cached_offscreen_transmission_bytes
                    <= MAX_CACHED_OFFSCREEN_KITTY_TRANSMISSION_BYTES
                && cached_offscreen_decoded_bytes <= MAX_CACHED_OFFSCREEN_KITTY_DECODED_BYTES
            {
                break;
            }
            if visible_image_ids.contains(&image_id) {
                continue;
            }
            evicted_image_deletion.push_str(&delete_kitty_image(image_id));
            if let Some(position) = self
                .uploaded_kitty_images
                .iter()
                .position(|(cached_id, _)| *cached_id == image_id)
            {
                let (_, cached_image) = self.uploaded_kitty_images.remove(position);
                cached_offscreen_image_count -= 1;
                cached_offscreen_transmission_bytes -= cached_image.transmission_bytes;
                cached_offscreen_decoded_bytes -= cached_image.estimated_decoded_bytes;
            }
        }
        (lines, evicted_image_deletion)
    }
}
