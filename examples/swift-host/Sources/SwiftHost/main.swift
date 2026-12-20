var checksum = 0
for sample in 0..<120 {
    checksum += countMultiples(40_000 + sample * 17, by: 3 + sample % 19)
}
print(checksum)
