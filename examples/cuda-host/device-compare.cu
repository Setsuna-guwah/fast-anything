#include <cuda.h>
#include <cuda_runtime.h>
#include <array>
#include <cstdio>
#include <cstdlib>

static void check_runtime(cudaError_t status) {
    if (status != cudaSuccess) {
        std::fprintf(stderr, "%s\n", cudaGetErrorString(status));
        std::exit(1);
    }
}

static void check_driver(CUresult status) {
    if (status != CUDA_SUCCESS) {
        const char *description = nullptr;
        cuGetErrorString(status, &description);
        std::fprintf(stderr, "%s\n", description ? description : "CUDA driver call failed");
        std::exit(1);
    }
}

__global__ void original_scale(int *out, int factor) {
    out[threadIdx.x] = static_cast<int>(threadIdx.x) * factor;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        std::fprintf(stderr, "usage: device-compare path/to/kernel.cubin\n");
        return 2;
    }
    constexpr int width = 32;
    std::array<int, width> original = {};
    std::array<int, width> candidate = {};
    int *device = nullptr;
    check_runtime(cudaMalloc(&device, sizeof(original)));
    check_driver(cuInit(0));
    CUmodule module;
    check_driver(cuModuleLoad(&module, argv[1]));
    CUfunction kernel;
    check_driver(cuModuleGetFunction(&kernel, module, "scale"));

    for (int factor : {-11, -1, 0, 1, 7}) {
        original_scale<<<1, width>>>(device, factor);
        check_runtime(cudaGetLastError());
        check_runtime(cudaMemcpy(original.data(), device, sizeof(original), cudaMemcpyDeviceToHost));

        CUdeviceptr pointer = reinterpret_cast<CUdeviceptr>(device);
        void *args[] = {&pointer, &factor};
        check_driver(cuLaunchKernel(kernel, 1, 1, 1, width, 1, 1, 0, nullptr, args, nullptr));
        check_runtime(cudaMemcpy(candidate.data(), device, sizeof(candidate), cudaMemcpyDeviceToHost));
        if (candidate != original) {
            std::fprintf(stderr, "GPU result differs for factor %d\n", factor);
            return 3;
        }
    }
    check_driver(cuModuleUnload(module));
    check_runtime(cudaFree(device));
    std::puts("160/160 CUDA device values match");
    return 0;
}
