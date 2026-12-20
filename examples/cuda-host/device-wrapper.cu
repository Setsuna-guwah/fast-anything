extern "C" __device__ int rust_scale_cell(int index, int factor);

extern "C" __global__ void scale(int *out, int factor) {
    out[threadIdx.x] = rust_scale_cell(static_cast<int>(threadIdx.x), factor);
}
