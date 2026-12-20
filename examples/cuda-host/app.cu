#include <cuda_runtime.h>
#include <cstdio>
#include <cstdlib>

static void check(cudaError_t status) {
    if (status != cudaSuccess) {
        std::fprintf(stderr, "%s\n", cudaGetErrorString(status));
        std::exit(1);
    }
}

__global__ void scale(int *out, int factor) {
    out[threadIdx.x] = static_cast<int>(threadIdx.x) * factor;
}

static int count_multiples(int limit, int divisor)
{
    if (limit <= 0 || divisor <= 0) return 0;
    int total = 0;
    for (int i = 0; i < limit; i++) {
        if (i % divisor == 0) total++;
    }
    return total;
}

int main() {
    int *device = nullptr;
    int host[32] = {};
    int checksum = 0;
    for (int i = 0; i < 120; i++) {
        checksum += count_multiples(40000 + i * 17, 3 + i % 19);
    }
    check(cudaMalloc(&device, sizeof host));
    cudaEvent_t start = nullptr;
    cudaEvent_t stop = nullptr;
    if (std::getenv("FAST_ANYTHING_CUDA_EVENTS")) {
        check(cudaEventCreate(&start));
        check(cudaEventCreate(&stop));
        check(cudaEventRecord(start));
    }
    scale<<<1, 32>>>(device, checksum);
    check(cudaGetLastError());
    if (stop) check(cudaEventRecord(stop));
    check(cudaMemcpy(host, device, sizeof host, cudaMemcpyDeviceToHost));
    if (stop) {
        float milliseconds;
        check(cudaEventSynchronize(stop));
        check(cudaEventElapsedTime(&milliseconds, start, stop));
        std::fprintf(stderr, "CUDA kernel: %.3f ms\n", milliseconds);
        check(cudaEventDestroy(start));
        check(cudaEventDestroy(stop));
    }
    check(cudaFree(device));
    if (host[7] != 7 * checksum || host[31] != 31 * checksum) return 2;
    std::printf("%d %d\n", checksum, host[31]);
    return 0;
}
