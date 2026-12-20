func countMultiples(_ limit: Int, by divisor: Int) -> Int {
    if limit <= 0 || divisor <= 0 { return 0 }
    var count = 0
    for value in 0..<limit {
        if value % divisor == 0 { count += 1 }
    }
    return count
}
