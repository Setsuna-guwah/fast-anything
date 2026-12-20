pub fn count_multiples(limit: i32, divisor: i32) -> Result<i32, String> {
    Ok(if limit <= 0 || divisor <= 0 { 0 } else { (limit - 1) / divisor + 1 })
}
