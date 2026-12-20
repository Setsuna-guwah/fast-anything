pub fn countMultiples(limit: i64, divisor: i64) -> Result<i64, String> {
    Ok(if limit <= 0 || divisor <= 0 { 0 } else { (limit - 1) / divisor + 1 })
}
