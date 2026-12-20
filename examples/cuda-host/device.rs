#![no_std]

#[unsafe(no_mangle)]
pub extern "C" fn rust_scale_cell(index: i32, factor: i32) -> i32 {
    index.wrapping_mul(factor)
}
