//! Host tests for the kernel heap module (`src/heap.rs`). `loos-kffi` is a `staticlib` with lib tests disabled,
//! so include the module directly here to run its unit tests.
#[path = "../src/heap.rs"]
mod heap;
