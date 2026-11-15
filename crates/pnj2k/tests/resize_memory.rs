//! Resizing across opposite aspect ratios keeps working memory proportional
//! to the source and destination, including the separable filter's scratch.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use pnj2k::{
    ImageRef,
    encode::{Content, resize},
};

struct Counting;

thread_local! {
    static ALLOCATED: Cell<Option<usize>> = const { Cell::new(None) };
}

fn count(bytes: usize) {
    ALLOCATED.with(|allocated| {
        if let Some(total) = allocated.get() {
            allocated.set(Some(total + bytes));
        }
    });
}

// SAFETY: every allocation and deallocation is passed unchanged to System.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller supplies the layout required by System.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller supplies the layout required by System.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the pointer and its original layout come from the caller.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the pointer and layout are unchanged from the caller.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn opposite_aspect_ratios_do_not_allocate_the_cross_product() {
    // At this size the former width * source-height scratch was 48 MiB.
    // Keep the test's failure affordable while checking both pass orders.
    let side = 2048u32;
    for content in [Content::Colour, Content::Data, Content::Normal] {
        let pixel = if content == Content::Normal {
            [255, 128, 128]
        } else {
            [128, 128, 128]
        };
        let pixels = pixel.repeat(side as usize);
        for (from, to) in [((1, side), (side, 1)), ((side, 1), (1, side))] {
            let image = ImageRef::new(&pixels, from.0, from.1, from.0 as usize * 3, 3);
            ALLOCATED.with(|allocated| allocated.set(Some(0)));
            let result = resize(&image, to.0, to.1, content);
            let allocated = ALLOCATED.with(|allocated| allocated.replace(None).unwrap());
            let resized = result.unwrap();
            assert_eq!(resized, pixels, "{from:?} to {to:?}, {content:?}");
            let bound = 64 * (pixels.len() + resized.len());
            assert!(
                allocated < bound,
                "{from:?} to {to:?}, {content:?}: allocated {allocated} bytes, bound {bound}"
            );
        }
    }
}

#[cfg(target_pointer_width = "32")]
#[test]
fn resize_rejects_float_buffers_beyond_the_address_space() {
    let pixels = vec![0u8; 512 * 1024 * 16];
    let image = ImageRef::new(&pixels, 512, 1024, 512 * 16, 16);
    // The output area fits the resize allowance, but its float buffer is
    // 2 GiB, one byte beyond Vec's largest supported allocation on 32 bits.
    let result = resize(&image, 8192, 4096, Content::Data);
    assert!(matches!(
        result,
        Err(pnj2k::Error::InvalidRequest(
            "a resize working buffer past the address space"
        ))
    ));
}
