// Frozen full-conversion baseline. Do not call the helpers in ycbcr.metal: a
// slowdown shared with the production kernel would cancel out of the ratio.
kernel void wsi_rs_ycbcr8_to_rgb8_u32_perf_reference(
    device const uchar *src [[buffer(0)]],
    device uchar *dst [[buffer(1)]],
    constant YcbcrToRgb8Params &params [[buffer(2)]],
    constant int *tables [[buffer(3)]],
    uint2 gid [[thread_position_in_grid]]
) {
    if (gid.x >= params.width || gid.y >= params.height) {
        return;
    }

    const uint src_idx = gid.y * params.src_pitch + gid.x * 3u;
    const uint dst_idx = gid.y * params.dst_pitch + gid.x * 3u;
    const int luma = int(src[src_idx]);
    const uint cb = uint(src[src_idx + 1u]);
    const uint cr = uint(src[src_idx + 2u]);
    const int red = luma + tables[cr];
    const int green = luma + ((tables[256u + cb] + tables[512u + cr]) >> 16);
    const int blue = luma + tables[768u + cb];
    dst[dst_idx] = uchar(clamp(red, 0, 255));
    dst[dst_idx + 1u] = uchar(clamp(green, 0, 255));
    dst[dst_idx + 2u] = uchar(clamp(blue, 0, 255));
}
