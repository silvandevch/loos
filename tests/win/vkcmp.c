/* Vulkan comparison test: one source for Linux (real Mesa/libvulkan) and LoOS PE
 * (loos-winrt vulkan-1.dll). Prints normalized lines "VKTEST nn name value".
 * Build Linux:  gcc -O2 -I<vkinc> vkcmp.c -ldl -o vkcmp_linux
 * Build PE:     x86_64-w64-mingw32-gcc -O2 -nostdlib -Wl,-e,start -Wl,--subsystem,console
 *               -I<vkinc> vkcmp.c -lkernel32 -luser32 -o vkcmp.exe
 */
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <vulkan/vulkan.h>
#include "vkcmp_spv.h"

#ifdef _WIN32
#include <windows.h>
/* -nostdlib PE build has no CRT: freestanding string helpers (volatile loops
 * so the compiler does not turn them back into calls to themselves). */
void *memcpy(void *dst, const void *src, size_t n) {
    volatile unsigned char *d = (volatile unsigned char *)dst;
    const volatile unsigned char *s = (const volatile unsigned char *)src;
    for (size_t i = 0; i < n; i++) d[i] = s[i];
    return dst;
}
void *memset(void *dst, int c, size_t n) {
    volatile unsigned char *d = (volatile unsigned char *)dst;
    for (size_t i = 0; i < n; i++) d[i] = (unsigned char)c;
    return dst;
}
int strcmp(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return (int)(unsigned char)*a - (int)(unsigned char)*b;
}
/* MinGW probes large frames via __chkstk_ms (in libgcc, absent with
 * -nostdlib). Touch each page of the incoming frame: rax = probe size. */
__attribute__((naked)) void ___chkstk_ms(void) {
    __asm__ volatile(
        "test %rax, %rax\n\t"
        "je 2f\n\t"
        "mov %rsp, %rcx\n\t"
        "sub %rax, %rcx\n\t"
        "1:\n\t"
        "add $4096, %rcx\n\t"
        "movb $0, -4096(%rcx)\n\t"
        "cmp %rsp, %rcx\n\t"
        "jb 1b\n\t"
        "2:\n\t"
        "ret"
    );
}
#else
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#endif

/* ---------- output ---------- */
static char linebuf[1024];
static int linelen;
static void out_raw(const char *s, int n) {
#ifdef _WIN32
    DWORD wr;
    WriteFile(GetStdHandle((DWORD)-11), s, (DWORD)n, &wr, NULL);
#else
    fwrite(s, 1, (size_t)n, stdout);
    fflush(stdout);
#endif
}
static void lb(const char *s) { while (*s && linelen < 1000) linebuf[linelen++] = *s++; }
static void lb_ch(char c) { if (linelen < 1000) linebuf[linelen++] = c; }
static void lb_u32(uint32_t v) {
    char tmp[16]; int n = 0;
    if (v == 0) { lb_ch('0'); return; }
    while (v) { tmp[n++] = (char)('0' + v % 10); v /= 10; }
    while (n) lb_ch(tmp[--n]);
}
static void lb_i32(int32_t v) { if (v < 0) { lb_ch('-'); lb_u32((uint32_t)(-(int64_t)v)); } else lb_u32((uint32_t)v); }
static void lb_hex8(uint32_t v) {
    const char *h = "0123456789abcdef";
    for (int i = 7; i >= 0; i--) lb_ch(h[(v >> (i * 4)) & 15]);
}
static void lb_fixed3(float f) {
    if (f < 0) { lb_ch('-'); f = -f; }
    uint32_t ip = (uint32_t)f;
    uint32_t frac = (uint32_t)((f - (float)ip) * 1000.0f + 0.5f);
    if (frac >= 1000) { ip++; frac = 0; }
    lb_u32(ip); lb_ch('.');
    lb_ch((char)('0' + (frac / 100) % 10));
    lb_ch((char)('0' + (frac / 10) % 10));
    lb_ch((char)('0' + frac % 10));
}
static void emit_line(int n, const char *name) {
    /* Build the whole line and write it in ONE call: the LoOS console flushes
     * per WriteFile batch and prefixes each batch, so split writes would
     * interleave "win: " markers inside the line. */
    static char full[1100];
    int fl = 0;
    const char *p = "VKTEST ";
    while (*p) full[fl++] = *p++;
    full[fl++] = (char)('0' + (n / 10) % 10);
    full[fl++] = (char)('0' + n % 10);
    full[fl++] = ' ';
    while (*name) full[fl++] = *name++;
    full[fl++] = ' ';
    for (int i = 0; i < linelen; i++) full[fl++] = linebuf[i];
    full[fl++] = '\n';
    out_raw(full, fl);
    linelen = 0;
}
static void fail_line(int n, const char *name, VkResult r) {
    lb("FAIL"); lb_i32((int32_t)r); emit_line(n, name);
}

/* ---------- vulkan function table ---------- */
#define F(name) static PFN_vk##name p_vk##name
F(EnumerateInstanceVersion);
F(CreateInstance); F(DestroyInstance);
F(EnumeratePhysicalDevices);
F(GetPhysicalDeviceProperties); F(GetPhysicalDeviceMemoryProperties);
F(GetPhysicalDeviceQueueFamilyProperties); F(GetPhysicalDeviceFormatProperties);
F(GetPhysicalDeviceFeatures2); F(EnumerateDeviceExtensionProperties);
F(CreateDevice); F(DestroyDevice); F(GetDeviceQueue);
F(CreateBuffer); F(DestroyBuffer); F(GetBufferMemoryRequirements);
F(CreateImage); F(DestroyImage); F(GetImageMemoryRequirements);
F(BindBufferMemory); F(BindImageMemory);
F(AllocateMemory); F(FreeMemory); F(MapMemory); F(UnmapMemory);
F(InvalidateMappedMemoryRanges);
F(CreateImageView); F(DestroyImageView);
F(CreateShaderModule); F(DestroyShaderModule);
F(CreateRenderPass); F(DestroyRenderPass);
F(CreateFramebuffer); F(DestroyFramebuffer);
F(CreateCommandPool); F(DestroyCommandPool);
F(AllocateCommandBuffers); F(FreeCommandBuffers);
F(BeginCommandBuffer); F(EndCommandBuffer); F(ResetCommandBuffer);
F(CreateFence); F(DestroyFence); F(WaitForFences); F(ResetFences);
F(QueueSubmit); F(QueueWaitIdle);
F(CreateGraphicsPipelines); F(CreateComputePipelines); F(DestroyPipeline);
F(CreatePipelineLayout); F(DestroyPipelineLayout);
F(CreateDescriptorSetLayout); F(DestroyDescriptorSetLayout);
F(CreateDescriptorPool); F(DestroyDescriptorPool);
F(AllocateDescriptorSets); F(FreeDescriptorSets); F(UpdateDescriptorSets);
F(CreateSampler); F(DestroySampler);
F(GetBufferDeviceAddress);
F(CreateAccelerationStructureKHR); F(DestroyAccelerationStructureKHR);
F(GetAccelerationStructureBuildSizesKHR);
F(CmdBuildAccelerationStructuresKHR);
F(GetAccelerationStructureDeviceAddressKHR);
F(CreateRayTracingPipelinesKHR); F(GetRayTracingShaderGroupHandlesKHR);
F(CmdTraceRaysKHR); F(CmdDrawMeshTasksEXT);
F(CmdBeginRenderPass); F(CmdEndRenderPass); F(CmdNextSubpass);
F(CmdBindPipeline); F(CmdBindDescriptorSets); F(CmdPushConstants);
F(CmdBindVertexBuffers); F(CmdDraw); F(CmdDispatch);
F(CmdCopyBuffer); F(CmdCopyBufferToImage); F(CmdCopyImageToBuffer);
F(CmdPipelineBarrier);
F(CmdFillBuffer); F(CmdBindIndexBuffer); F(CmdDrawIndexed); F(CmdSetScissor); F(CmdSetViewport);
F(CmdBeginRendering); F(CmdEndRendering); F(CmdExecuteCommands);
F(CreateSemaphore); F(SignalSemaphore); F(GetSemaphoreCounterValue);
F(CreateQueryPool); F(CmdResetQueryPool); F(CmdWriteTimestamp); F(GetQueryPoolResults);
F(GetFenceStatus);
F(CmdDrawIndirect); F(CmdDrawIndirectCount); F(CmdDrawIndexedIndirectCount);
F(CreateEvent); F(CmdSetEvent); F(GetEventStatus);
F(QueueSubmit2);
F(CmdBeginQuery); F(CmdEndQuery); F(CreateBufferView); F(CmdResetEvent);
F(CmdBlitImage); F(CmdResolveImage); F(CmdCopyImage);
F(CmdClearColorImage); F(CmdClearDepthStencilImage);
F(CmdBeginConditionalRenderingEXT); F(CmdEndConditionalRenderingEXT);
F(CmdPushDescriptorSetKHR);
F(CmdBindTransformFeedbackBuffersEXT); F(CmdBeginTransformFeedbackEXT); F(CmdEndTransformFeedbackEXT);
F(CmdDispatchIndirect);

static void *sym(const char *name) {
#ifdef _WIN32
    extern void *g_lib;
    return (void *)GetProcAddress((HINSTANCE)g_lib, name);
#else
    extern void *g_lib;
    return dlsym(g_lib, name);
#endif
}
void *g_lib;
#define LOAD(n) do { p_vk##n = (PFN_vk##n)sym("vk"#n); } while (0)
F(GetInstanceProcAddr); F(GetDeviceProcAddr);
static int load_all(void) {
#ifdef _WIN32
    g_lib = (void *)LoadLibraryA("vulkan-1.dll");
#else
    g_lib = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_GLOBAL);
    if (!g_lib) g_lib = dlopen("libvulkan.so", RTLD_NOW | RTLD_GLOBAL);
#endif
    if (!g_lib) return -1;
    LOAD(EnumerateInstanceVersion); LOAD(CreateInstance); LOAD(DestroyInstance);
    LOAD(EnumeratePhysicalDevices); LOAD(GetPhysicalDeviceProperties);
    LOAD(GetPhysicalDeviceMemoryProperties); LOAD(GetPhysicalDeviceQueueFamilyProperties);
    LOAD(GetPhysicalDeviceFormatProperties); LOAD(GetPhysicalDeviceFeatures2); LOAD(EnumerateDeviceExtensionProperties);
    LOAD(CreateDevice); LOAD(DestroyDevice); LOAD(GetDeviceQueue);
    LOAD(CreateBuffer); LOAD(DestroyBuffer); LOAD(GetBufferMemoryRequirements);
    LOAD(CreateImage); LOAD(DestroyImage); LOAD(GetImageMemoryRequirements);
    LOAD(BindBufferMemory); LOAD(BindImageMemory);
    LOAD(AllocateMemory); LOAD(FreeMemory); LOAD(MapMemory); LOAD(UnmapMemory);
    LOAD(InvalidateMappedMemoryRanges);
    LOAD(CreateImageView); LOAD(DestroyImageView);
    LOAD(CreateShaderModule); LOAD(DestroyShaderModule);
    LOAD(CreateRenderPass); LOAD(DestroyRenderPass);
    LOAD(CreateFramebuffer); LOAD(DestroyFramebuffer);
    LOAD(CreateCommandPool); LOAD(DestroyCommandPool);
    LOAD(AllocateCommandBuffers); LOAD(FreeCommandBuffers);
    LOAD(BeginCommandBuffer); LOAD(EndCommandBuffer); LOAD(ResetCommandBuffer);
    LOAD(CreateFence); LOAD(DestroyFence); LOAD(WaitForFences); LOAD(ResetFences);
    LOAD(QueueSubmit); LOAD(QueueWaitIdle);
    LOAD(CreateGraphicsPipelines); LOAD(CreateComputePipelines); LOAD(DestroyPipeline);
    LOAD(CreatePipelineLayout); LOAD(DestroyPipelineLayout);
    LOAD(CreateDescriptorSetLayout); LOAD(DestroyDescriptorSetLayout);
    LOAD(CreateDescriptorPool); LOAD(DestroyDescriptorPool);
    LOAD(AllocateDescriptorSets); LOAD(FreeDescriptorSets); LOAD(UpdateDescriptorSets);
    LOAD(CreateSampler); LOAD(DestroySampler);
    LOAD(GetBufferDeviceAddress);
    LOAD(CreateAccelerationStructureKHR); LOAD(DestroyAccelerationStructureKHR);
    LOAD(GetAccelerationStructureBuildSizesKHR); LOAD(CmdBuildAccelerationStructuresKHR);
    LOAD(GetAccelerationStructureDeviceAddressKHR);
    LOAD(CreateRayTracingPipelinesKHR); LOAD(GetRayTracingShaderGroupHandlesKHR);
    LOAD(CmdTraceRaysKHR); LOAD(CmdDrawMeshTasksEXT);
    LOAD(CmdBeginRenderPass); LOAD(CmdEndRenderPass); LOAD(CmdNextSubpass);
    LOAD(CmdBindPipeline); LOAD(CmdBindDescriptorSets); LOAD(CmdPushConstants);
    LOAD(CmdBindVertexBuffers); LOAD(CmdDraw); LOAD(CmdDispatch);
    LOAD(CmdCopyBuffer); LOAD(CmdCopyBufferToImage); LOAD(CmdCopyImageToBuffer);
    LOAD(CmdPipelineBarrier);
    LOAD(CmdFillBuffer); LOAD(CmdBindIndexBuffer); LOAD(CmdDrawIndexed); LOAD(CmdSetScissor); LOAD(CmdSetViewport);
    LOAD(CmdBeginRendering); LOAD(CmdEndRendering); LOAD(CmdExecuteCommands);
    LOAD(CreateSemaphore); LOAD(SignalSemaphore); LOAD(GetSemaphoreCounterValue);
    LOAD(CreateQueryPool); LOAD(CmdResetQueryPool); LOAD(CmdWriteTimestamp); LOAD(GetQueryPoolResults);
    LOAD(GetFenceStatus);
    LOAD(CmdDrawIndirect); LOAD(CmdDrawIndirectCount); LOAD(CmdDrawIndexedIndirectCount);
    LOAD(CreateEvent); LOAD(CmdSetEvent); LOAD(GetEventStatus);
    LOAD(QueueSubmit2);
    LOAD(CmdBeginQuery); LOAD(CmdEndQuery); LOAD(CreateBufferView); LOAD(CmdResetEvent);
    LOAD(CmdBlitImage); LOAD(CmdResolveImage); LOAD(CmdCopyImage);
    LOAD(CmdClearColorImage); LOAD(CmdClearDepthStencilImage);
    LOAD(CmdBeginConditionalRenderingEXT); LOAD(CmdEndConditionalRenderingEXT);
    LOAD(CmdPushDescriptorSetKHR);
    LOAD(CmdBindTransformFeedbackBuffersEXT); LOAD(CmdBeginTransformFeedbackEXT); LOAD(CmdEndTransformFeedbackEXT);
    LOAD(CmdDispatchIndirect);
    LOAD(GetInstanceProcAddr); LOAD(GetDeviceProcAddr);
    return p_vkCreateInstance ? 0 : -1;
}

/* ---------- globals ---------- */
static VkInstance inst;
static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static VkCommandPool pool;
static VkFence fence;
static VkPhysicalDeviceMemoryProperties memprops;
static int cur_test;

#define CHK(expr) do { VkResult _r = (expr); if (_r != VK_SUCCESS) { fail_line(cur_test, CURNAME, _r); return; } } while (0)
#define CHK_NR(expr) do { VkResult _r = (expr); if (_r != VK_SUCCESS) { fail_line(cur_test, CURNAME, _r); return _r; } } while (0)

static uint32_t find_mem_type(uint32_t type_bits, VkMemoryPropertyFlags props) {
    for (uint32_t i = 0; i < memprops.memoryTypeCount; i++)
        if ((type_bits & (1u << i)) && (memprops.memoryTypes[i].propertyFlags & props) == props) return i;
    return 0;
}
static void *xmap(VkDeviceMemory mem, VkDeviceSize off, VkDeviceSize size) {
    void *p = NULL;
    if (p_vkMapMemory(dev, mem, off, size, 0, &p) != VK_SUCCESS) return NULL;
    return p;
}
static void xunmap(VkDeviceMemory mem) { p_vkUnmapMemory(dev, mem); }

typedef struct { VkBuffer buf; VkDeviceMemory mem; void *va; } Buf;
static int make_buf(uint64_t size, VkBufferUsageFlags usage, Buf *out) {
    VkBufferCreateInfo ci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, NULL, 0, size, usage, VK_SHARING_MODE_EXCLUSIVE, 0, NULL };
    VkResult r = p_vkCreateBuffer(dev, &ci, NULL, &out->buf);
    if (r) return (int)r;
    VkMemoryRequirements req;
    p_vkGetBufferMemoryRequirements(dev, out->buf, &req);
    uint32_t ti = find_mem_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, req.size, ti };
    r = p_vkAllocateMemory(dev, &ai, NULL, &out->mem);
    if (r) return (int)r;
    r = p_vkBindBufferMemory(dev, out->buf, out->mem, 0);
    if (r) return (int)r;
    out->va = xmap(out->mem, 0, size);
    return out->va ? 0 : -1;
}

static VkCommandBuffer fresh_cmd(void) {
    VkCommandBufferAllocateInfo ai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, NULL, pool, VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1 };
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    p_vkAllocateCommandBuffers(dev, &ai, &cmd);
    VkCommandBufferBeginInfo bi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, NULL, VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, NULL };
    p_vkBeginCommandBuffer(cmd, &bi);
    return cmd;
}
static void submit_wait(VkCommandBuffer cmd) {
    p_vkEndCommandBuffer(cmd);
    VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO, NULL, 0, NULL, NULL, 1, &cmd, 0, NULL };
    p_vkQueueSubmit(queue, 1, &si, fence);
    p_vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX);
    p_vkResetFences(dev, 1, &fence);
    p_vkFreeCommandBuffers(dev, pool, 1, &cmd);
}
static void barrier_image(VkCommandBuffer cmd, VkImage img, VkImageAspectFlags aspect, VkImageLayout oldL, VkImageLayout newL) {
    VkImageMemoryBarrier b = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL,
        VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT, oldL, newL,
        VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, img, { aspect, 0, 1, 0, 1 } };
    p_vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b);
}

typedef struct {
    VkImage color, depth, resolve;
    VkImageView cv, dv, rv;
    VkRenderPass rp;
    VkFramebuffer fb;
    uint32_t w, h, samples;
} Target;

static VkImageView make_view(VkImage img, VkFormat fmt) {
    VkImageViewCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, img, VK_IMAGE_VIEW_TYPE_2D, fmt,
        { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
        { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 } };
    VkImageView v = VK_NULL_HANDLE;
    p_vkCreateImageView(dev, &ci, NULL, &v);
    return v;
}
static VkImage make_img(uint32_t w, uint32_t h, VkFormat fmt, VkImageUsageFlags usage, VkSampleCountFlagBits samples) {
    VkImageCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, NULL, 0, VK_IMAGE_TYPE_2D, fmt, { w, h, 1 }, 1, 1, samples,
        VK_IMAGE_TILING_OPTIMAL, usage, VK_SHARING_MODE_EXCLUSIVE, 0, NULL, VK_IMAGE_LAYOUT_UNDEFINED };
    VkImage img = VK_NULL_HANDLE;
    if (p_vkCreateImage(dev, &ci, NULL, &img) != VK_SUCCESS) return VK_NULL_HANDLE;
    VkMemoryRequirements req;
    p_vkGetImageMemoryRequirements(dev, img, &req);
    uint32_t ti = find_mem_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (memprops.memoryTypes[ti].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT == 0)
        ti = find_mem_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, req.size, ti };
    VkDeviceMemory mem = VK_NULL_HANDLE;
    if (p_vkAllocateMemory(dev, &ai, NULL, &mem) != VK_SUCCESS) return VK_NULL_HANDLE;
    p_vkBindImageMemory(dev, img, mem, 0);
    return img;
}
static VkImage make_img_mip(uint32_t w, uint32_t h, uint32_t mips, uint32_t layers, VkImageCreateFlags flags, VkFormat fmt, VkImageUsageFlags usage) {
    VkImageCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, NULL, flags, VK_IMAGE_TYPE_2D, fmt, { w, h, 1 }, mips, layers, VK_SAMPLE_COUNT_1_BIT,
        VK_IMAGE_TILING_OPTIMAL, usage, VK_SHARING_MODE_EXCLUSIVE, 0, NULL, VK_IMAGE_LAYOUT_UNDEFINED };
    VkImage img = VK_NULL_HANDLE;
    if (p_vkCreateImage(dev, &ci, NULL, &img) != VK_SUCCESS) return VK_NULL_HANDLE;
    VkMemoryRequirements req;
    p_vkGetImageMemoryRequirements(dev, img, &req);
    uint32_t ti = find_mem_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (memprops.memoryTypes[ti].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT == 0)
        ti = find_mem_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, req.size, ti };
    VkDeviceMemory mem = VK_NULL_HANDLE;
    if (p_vkAllocateMemory(dev, &ai, NULL, &mem) != VK_SUCCESS) return VK_NULL_HANDLE;
    p_vkBindImageMemory(dev, img, mem, 0);
    return img;
}
/* Upload bytes to an image via a staging buffer + CmdCopyBufferToImage. */
static int stage_upload(VkImage img, const unsigned char *data, uint32_t bytes, const VkBufferImageCopy *regions, uint32_t nregions) {
    Buf sb;
    if (make_buf(bytes, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &sb) != 0) return -1;
    memcpy(sb.va, data, bytes);
    xunmap(sb.mem);
    VkCommandBuffer cmd = fresh_cmd();
    VkImageSubresourceRange full = { VK_IMAGE_ASPECT_COLOR_BIT, 0, VK_REMAINING_MIP_LEVELS, 0, VK_REMAINING_ARRAY_LAYERS };
    VkImageMemoryBarrier b1 = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, img, full };
    p_vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b1);
    p_vkCmdCopyBufferToImage(cmd, sb.buf, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, nregions, regions);
    VkImageMemoryBarrier b2 = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, VK_ACCESS_TRANSFER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, img, full };
    p_vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 0, NULL, 0, NULL, 1, &b2);
    submit_wait(cmd);
    return 0;
}
/* samples: 1 = single colour; 4 = MSAA colour + resolve. depth_fmt 0 = none. */
static int make_target(Target *t, uint32_t w, uint32_t h, VkFormat fmt, uint32_t samples, VkFormat depth_fmt) {
    memset(t, 0, sizeof *t);
    t->w = w; t->h = h; t->samples = samples;
    VkSampleCountFlagBits sc = samples == 4 ? VK_SAMPLE_COUNT_4_BIT : VK_SAMPLE_COUNT_1_BIT;
    VkAttachmentDescription atts[3];
    VkAttachmentReference refs[3];
    uint32_t natt = 0;
    t->color = make_img(w, h, fmt, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, sc);
    t->cv = make_view(t->color, fmt);
    atts[natt] = (VkAttachmentDescription){ 0, fmt, sc, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    refs[0] = (VkAttachmentReference){ natt, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    natt++;
    int color_idx = 0, depth_idx = -1, resolve_idx = -1;
    if (samples > 1) {
        t->resolve = make_img(w, h, fmt, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        t->rv = make_view(t->resolve, fmt);
        atts[natt] = (VkAttachmentDescription){ 0, fmt, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        resolve_idx = (int)natt;
        natt++;
    }
    if (depth_fmt) {
        t->depth = make_img(w, h, depth_fmt, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, sc);
        VkImageViewCreateInfo ci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, t->depth, VK_IMAGE_VIEW_TYPE_2D, depth_fmt,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { (depth_fmt == VK_FORMAT_D24_UNORM_S8_UINT || depth_fmt == VK_FORMAT_D32_SFLOAT_S8_UINT)
                  ? (VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT) : VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1 } };
        p_vkCreateImageView(dev, &ci, NULL, &t->dv);
        atts[natt] = (VkAttachmentDescription){ 0, depth_fmt, sc, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL };
        depth_idx = (int)natt;
        natt++;
    }
    VkAttachmentReference resolve_ref = { VK_ATTACHMENT_UNUSED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    if (resolve_idx >= 0) resolve_ref.attachment = (uint32_t)resolve_idx;
    VkAttachmentReference depth_ref = { 0, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL };
    VkSubpassDescription sub = { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 1, &refs[0], depth_fmt ? NULL : &resolve_ref, depth_fmt ? &depth_ref : NULL, 0, NULL };
    if (resolve_idx >= 0) sub.pResolveAttachments = &resolve_ref;
    if (depth_idx >= 0) depth_ref.attachment = (uint32_t)depth_idx;
    VkRenderPassCreateInfo rpci = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, natt, atts, 1, &sub, 0, NULL };
    if (p_vkCreateRenderPass(dev, &rpci, NULL, &t->rp) != VK_SUCCESS) return -1;
    VkImageView views[3];
    uint32_t nv = 0;
    views[nv++] = t->cv;
    if (resolve_idx >= 0) views[nv++] = t->rv;
    if (depth_idx >= 0) views[nv++] = t->dv;
    (void)color_idx;
    VkFramebufferCreateInfo fci = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, t->rp, nv, views, w, h, 1 };
    return p_vkCreateFramebuffer(dev, &fci, NULL, &t->fb) == VK_SUCCESS ? 0 : -1;
}
static void *copy_out(Target *t, VkImage img, VkImageAspectFlags aspect, VkImageLayout cur, uint32_t *out_bytes) {
    Buf rb;
    uint32_t bytes = t->w * t->h * 4;
    if (make_buf(bytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &rb) != 0) return NULL;
    VkCommandBuffer cmd = fresh_cmd();
    barrier_image(cmd, img, aspect, cur, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    VkBufferImageCopy region = { 0, 0, 0, { aspect, 0, 0, 1 }, { 0, 0, 0 }, { t->w, t->h, 1 } };
    p_vkCmdCopyImageToBuffer(cmd, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, rb.buf, 1, &region);
    submit_wait(cmd);
    /* invalidate in case the readback type is not coherent on this driver */
    VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, rb.mem, 0, VK_WHOLE_SIZE };
    p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
    if (out_bytes) *out_bytes = bytes;
    return rb.va;
}
static VkShaderModule make_shader(const uint32_t *code, uint32_t words) {
    VkShaderModuleCreateInfo ci = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, NULL, 0, (size_t)words * 4, code };
    VkShaderModule m = VK_NULL_HANDLE;
    p_vkCreateShaderModule(dev, &ci, NULL, &m);
    return m;
}
#define WORDS(a) ((uint32_t)(sizeof(a) / sizeof((a)[0])))

static VkPipelineLayout make_layout(const VkDescriptorSetLayout *dsl, uint32_t push_size) {
    VkPushConstantRange pr = { VK_SHADER_STAGE_ALL_GRAPHICS | VK_SHADER_STAGE_COMPUTE_BIT, 0, push_size };
    VkPipelineLayoutCreateInfo ci = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, NULL, 0, dsl ? 1 : 0, dsl, push_size ? 1 : 0, push_size ? &pr : NULL };
    VkPipelineLayout l = VK_NULL_HANDLE;
    p_vkCreatePipelineLayout(dev, &ci, NULL, &l);
    return l;
}
static int gfx_blend;
static int gfx_cull;    /* 0 none, 1 back, 2 front */
static int gfx_logic_on;
static int gfx_logic_op;
static int gfx_bias_on;
static int gfx_a2c;
static int gfx_subpass;
static int gfx_divisor;
static float gfx_bias_factor;
static float gfx_bias_slope;
static int gfx_restart;
static int gfx_dyn_scissor;
static int gfx_stencil_mode; /* 0 none, 1 REPLACE/always, 2 KEEP/equal */
static int gfx_stencil_ref;
static VkPipeline make_gfx(VkShaderModule vs, VkShaderModule fs, VkRenderPass rp, VkPipelineLayout layout,
                           VkPrimitiveTopology topology, float line_width, uint32_t samples, int depthmode,
                           const VkVertexInputBindingDescription *binds, uint32_t nbinds,
                           const VkVertexInputAttributeDescription *attrs, uint32_t nattrs) {
    VkPipelineShaderStageCreateInfo stages[2] = {
        { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
        { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
    };
    VkVertexInputBindingDivisorDescriptionEXT div1 = { 1, (uint32_t)gfx_divisor };
    VkPipelineVertexInputDivisorStateCreateInfoEXT divstate = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_DIVISOR_STATE_CREATE_INFO_EXT, NULL, gfx_divisor ? 1u : 0u, gfx_divisor ? &div1 : NULL };
    VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, gfx_divisor ? &divstate : NULL, 0, nbinds, binds, nattrs, attrs };
    VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, topology, gfx_restart ? VK_TRUE : VK_FALSE };
    VkViewport vp = { 0, 0, 64, 64, 0, 1 };
    VkRect2D sc = { { 0, 0 }, { 64, 64 } };
    VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
    VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE,
        VK_POLYGON_MODE_FILL, gfx_cull == 1 ? VK_CULL_MODE_BACK_BIT : gfx_cull == 2 ? VK_CULL_MODE_FRONT_BIT : VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, gfx_bias_on ? VK_TRUE : VK_FALSE, gfx_bias_factor, 0.0f, gfx_bias_slope, line_width };
    VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0,
        samples >= 4 ? VK_SAMPLE_COUNT_4_BIT : VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, gfx_a2c ? VK_TRUE : VK_FALSE, VK_FALSE };
    VkPipelineDepthStencilStateCreateInfo dss;
    memset(&dss, 0, sizeof dss);
    dss.sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO;
    if (depthmode) {
        dss.depthTestEnable = VK_TRUE;
        dss.depthWriteEnable = (depthmode == 2 || depthmode == 3) ? VK_TRUE : VK_FALSE;
        dss.depthCompareOp = depthmode == 2 ? VK_COMPARE_OP_ALWAYS
            : depthmode == 3 ? VK_COMPARE_OP_LESS : VK_COMPARE_OP_LESS_OR_EQUAL;
    }
    if (gfx_stencil_mode) {
        VkStencilOpState ss = { VK_STENCIL_OP_KEEP, VK_STENCIL_OP_REPLACE, VK_STENCIL_OP_KEEP, VK_COMPARE_OP_ALWAYS, 0xff, 0xff, (uint32_t)gfx_stencil_ref };
        VkStencilOpState sk = { VK_STENCIL_OP_KEEP, VK_STENCIL_OP_KEEP, VK_STENCIL_OP_KEEP, VK_COMPARE_OP_EQUAL, 0xff, 0xff, (uint32_t)gfx_stencil_ref };
        dss.stencilTestEnable = VK_TRUE;
        dss.front = gfx_stencil_mode == 2 ? sk : ss;
        if (gfx_stencil_mode == 3) {
            dss.front.passOp = VK_STENCIL_OP_INCREMENT_AND_CLAMP;
            dss.back.passOp = VK_STENCIL_OP_INCREMENT_AND_CLAMP;
        }
        dss.back = dss.front;
    } else {
        dss.stencilTestEnable = VK_FALSE;
    }
    VkPipelineColorBlendAttachmentState ba = { gfx_blend ? VK_TRUE : VK_FALSE, VK_BLEND_FACTOR_SRC_ALPHA, VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_SRC_ALPHA, VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA, VK_BLEND_OP_ADD, 0xf };
    if (!gfx_blend) { ba.srcColorBlendFactor = VK_BLEND_FACTOR_ONE; ba.dstColorBlendFactor = VK_BLEND_FACTOR_ZERO; ba.srcAlphaBlendFactor = VK_BLEND_FACTOR_ONE; ba.dstAlphaBlendFactor = VK_BLEND_FACTOR_ZERO; }
    static const VkDynamicState dyn_scissor[] = { VK_DYNAMIC_STATE_SCISSOR };
    static const VkDynamicState dyn_viewport_scissor[] = { VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR };
    VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, gfx_logic_on ? VK_TRUE : VK_FALSE, gfx_logic_on ? (VkLogicOp)gfx_logic_op : VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
    VkPipelineDynamicStateCreateInfo dyn = { VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO, NULL, 0,
        gfx_dyn_scissor ? 2u : 0u, gfx_dyn_scissor ? dyn_viewport_scissor : NULL };
    (void)dyn_scissor;
    VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 2, stages, vs ? &vi : NULL, &ia, NULL, &vps, &rz, &ms,
        depthmode ? &dss : NULL, &cb, gfx_dyn_scissor ? &dyn : NULL, layout, rp, (uint32_t)gfx_subpass, VK_NULL_HANDLE, -1 };
    VkPipeline pipe = VK_NULL_HANDLE;
    p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe);
    return pipe;
}
static void draw_fullscreen(VkCommandBuffer cmd, Target *t, VkPipeline pipe, VkPipelineLayout layout, const float *push16, uint32_t push_bytes, VkBuffer vb, uint32_t vcount, float clear_r, float clear_g, float clear_b, float depth_clear) {
    (void)layout; (void)push16;
    VkClearValue clears[3];
    memset(clears, 0, sizeof clears);
    clears[0].color.float32[0] = clear_r; clears[0].color.float32[1] = clear_g; clears[0].color.float32[2] = clear_b; clears[0].color.float32[3] = 1;
    clears[1].depthStencil.depth = depth_clear;
    clears[1].depthStencil.stencil = 0;
    VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, t->rp, t->fb, { { 0, 0 }, { t->w, t->h } }, 3, clears };
    p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
    p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
    if (push16) p_vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, push_bytes, push16);
    if (vb) {
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb, &off);
    }
    p_vkCmdDraw(cmd, vcount, 1, 0, 0);
    p_vkCmdEndRenderPass(cmd);
}
static void fill_buf_floats(Buf *b, const float *vals, int n) {
    float *p = (float *)b->va;
    for (int i = 0; i < n; i++) p[i] = vals[i];
    /* flush not needed: host-visible+coherent chosen by make_buf */
    (void)b;
}

static const char *CURNAME;
static void run_all(void);
#ifdef _WIN32
void start(void) { run_all(); ExitProcess(0); }
#else
int main(void) { run_all(); return 0; }
#endif

static void run_all(void) {
    if (load_all() != 0) { lb("FAILLOAD"); emit_line(0, "load"); return; }
    uint32_t api = 0;
    if (p_vkEnumerateInstanceVersion) p_vkEnumerateInstanceVersion(&api);
    const char *exts[] = { VK_KHR_SURFACE_EXTENSION_NAME };
    VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO, NULL, "vkcmp", 1, "vkcmp", 1, api ? api : VK_API_VERSION_1_4 };
    VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, NULL, 0, &app, 0, NULL, 0, NULL };
    (void)exts;
    cur_test = 1; CURNAME = "instance";
    CHK(p_vkCreateInstance(&ici, NULL, &inst));
    uint32_t ndev = 0;
    p_vkEnumeratePhysicalDevices(inst, &ndev, NULL);
    VkPhysicalDevice *devs = (VkPhysicalDevice *)linebuf; /* scratch reuse is unsafe; use static below */
    static VkPhysicalDevice devlist[8];
    devs = devlist;
    if (ndev > 8) ndev = 8;
    p_vkEnumeratePhysicalDevices(inst, &ndev, devs);
    phys = ndev ? devs[0] : VK_NULL_HANDLE;
    lb_u32(VK_VERSION_MAJOR(api ? api : VK_API_VERSION_1_4)); lb_ch('.'); lb_u32(VK_VERSION_MINOR(api ? api : VK_API_VERSION_1_4));
    emit_line(1, "api_version");
    linelen = 0; lb_u32(ndev); emit_line(2, "device_count");
    VkPhysicalDeviceMemoryProperties mp;
    p_vkGetPhysicalDeviceMemoryProperties(phys, &mp);
    memprops = mp;
    VkQueueFamilyProperties qf[4];
    uint32_t nqf = 4;
    p_vkGetPhysicalDeviceQueueFamilyProperties(phys, &nqf, qf);
    linelen = 0; lb_u32(nqf > 0 ? (qf[0].queueFlags & 0x7) : 0); emit_line(3, "queue_flags");
    linelen = 0; lb_u32(nqf > 0 ? qf[0].queueCount : 0); emit_line(4, "queue_count");
    int host_coh = 0, dev_local = 0;
    uint64_t heap0 = 0;
    for (uint32_t i = 0; i < mp.memoryTypeCount; i++) {
        if ((mp.memoryTypes[i].propertyFlags & (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) == (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) host_coh = 1;
        if (mp.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) dev_local = 1;
    }
    if (mp.memoryHeapCount) heap0 = mp.memoryHeaps[0].size;
    linelen = 0; lb_u32((uint32_t)host_coh); emit_line(5, "host_coherent_exists");
    linelen = 0; lb_u32((uint32_t)(mp.memoryTypeCount >= 1)); emit_line(6, "mem_types_ok"); (void)dev_local;
    linelen = 0; lb_u32(heap0 >= (1ull << 30) ? 1 : 0); emit_line(7, "heap_bucket");
    VkFormatProperties fp;
    p_vkGetPhysicalDeviceFormatProperties(phys, VK_FORMAT_B8G8R8A8_UNORM, &fp);
    linelen = 0; lb_u32((fp.optimalTilingFeatures & VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT) ? 1 : 0); emit_line(8, "format_optimal");
    {
        VkPhysicalDeviceProperties props;
        p_vkGetPhysicalDeviceProperties(phys, &props);
        linelen = 0; lb_u32(props.limits.maxViewportDimensions[0] >= 8192 ? 1 : 0); emit_line(9, "viewport_bucket");
    }
    /* device with features we need */
    {
        VkPhysicalDeviceFeatures2 f2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, NULL, { 0 } };
        VkPhysicalDeviceBufferDeviceAddressFeatures bda = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES_KHR, NULL, VK_TRUE };
        VkPhysicalDeviceRayQueryFeaturesKHR rq = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR, NULL, VK_TRUE };
        VkPhysicalDeviceAccelerationStructureFeaturesKHR asf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR, NULL, VK_TRUE };
        VkPhysicalDeviceRayTracingPipelineFeaturesKHR rtp = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_PIPELINE_FEATURES_KHR, NULL, VK_TRUE, VK_FALSE, VK_FALSE, VK_FALSE, VK_TRUE };
        VkPhysicalDeviceMeshShaderFeaturesEXT mf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT, NULL, VK_TRUE, VK_TRUE };
        VkPhysicalDeviceCooperativeMatrixFeaturesKHR cmf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_KHR, NULL, VK_TRUE };
        VkPhysicalDeviceConditionalRenderingFeaturesEXT crf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CONDITIONAL_RENDERING_FEATURES_EXT, NULL, VK_TRUE };
        VkPhysicalDeviceMultiviewFeaturesKHR mvf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MULTIVIEW_FEATURES_KHR, NULL, VK_TRUE, VK_FALSE, VK_FALSE };
        VkPhysicalDeviceTransformFeedbackFeaturesEXT tff = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_FEATURES_EXT, NULL, VK_TRUE, VK_FALSE };
        f2.pNext = &bda; bda.pNext = &rq; rq.pNext = &asf; asf.pNext = &rtp; rtp.pNext = &mf; mf.pNext = &cmf; cmf.pNext = &crf; crf.pNext = &mvf; mvf.pNext = &tff;
        /* query support first (zero the bools, read back) */
        VkPhysicalDeviceFeatures2 q2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, NULL, { 0 } };
        VkPhysicalDeviceBufferDeviceAddressFeatures qb = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceRayQueryFeaturesKHR qr = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceAccelerationStructureFeaturesKHR qa = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceRayTracingPipelineFeaturesKHR qp = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_PIPELINE_FEATURES_KHR, NULL, VK_FALSE, VK_FALSE, VK_FALSE, VK_FALSE, VK_FALSE };
        VkPhysicalDeviceMeshShaderFeaturesEXT qm = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT, NULL, VK_FALSE, VK_FALSE };
        VkPhysicalDeviceCooperativeMatrixFeaturesKHR qc = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceConditionalRenderingFeaturesEXT qcr = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CONDITIONAL_RENDERING_FEATURES_EXT, NULL, VK_FALSE };
        VkPhysicalDeviceMultiviewFeaturesKHR qmv = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MULTIVIEW_FEATURES_KHR, NULL, VK_FALSE, VK_FALSE, VK_FALSE };
        VkPhysicalDeviceTransformFeedbackFeaturesEXT qtf = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_FEATURES_EXT, NULL, VK_FALSE, VK_FALSE };
        q2.pNext = &qb; qb.pNext = &qr; qr.pNext = &qa; qa.pNext = &qp; qp.pNext = &qm; qm.pNext = &qc; qc.pNext = &qcr; qcr.pNext = &qmv; qmv.pNext = &qtf;
        if (p_vkGetPhysicalDeviceFeatures2) {
            p_vkGetPhysicalDeviceFeatures2(phys, &q2);
            bda.bufferDeviceAddress = qb.bufferDeviceAddress;
            rq.rayQuery = qr.rayQuery;
            asf.accelerationStructure = qa.accelerationStructure;
            rtp.rayTracingPipeline = qp.rayTracingPipeline;
            rtp.rayTraversalPrimitiveCulling = qp.rayTraversalPrimitiveCulling;
            mf.meshShader = qm.meshShader;
            mf.taskShader = qm.taskShader;
            cmf.cooperativeMatrix = qc.cooperativeMatrix;
            crf.conditionalRendering = qcr.conditionalRendering;
            mvf.multiview = qmv.multiview;
            tff.transformFeedback = qtf.transformFeedback;
        }
        float prio = 1.0f;
        VkDeviceQueueCreateInfo qci = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, NULL, 0, 0, 1, &prio };
        const char *wanted[] = { VK_KHR_SWAPCHAIN_EXTENSION_NAME, VK_KHR_ACCELERATION_STRUCTURE_EXTENSION_NAME, VK_KHR_RAY_TRACING_PIPELINE_EXTENSION_NAME, VK_KHR_RAY_QUERY_EXTENSION_NAME, VK_KHR_DEFERRED_HOST_OPERATIONS_EXTENSION_NAME, VK_EXT_MESH_SHADER_EXTENSION_NAME, VK_KHR_COOPERATIVE_MATRIX_EXTENSION_NAME, VK_NV_COOPERATIVE_MATRIX_EXTENSION_NAME, VK_EXT_CONDITIONAL_RENDERING_EXTENSION_NAME, VK_KHR_PUSH_DESCRIPTOR_EXTENSION_NAME, VK_KHR_MULTIVIEW_EXTENSION_NAME, VK_KHR_DEPTH_STENCIL_RESOLVE_EXTENSION_NAME, VK_EXT_TRANSFORM_FEEDBACK_EXTENSION_NAME };
        const char *dexts[32];
        uint32_t ndext = 0;
        {
            uint32_t navail = 0;
            if (p_vkEnumerateDeviceExtensionProperties) p_vkEnumerateDeviceExtensionProperties(phys, NULL, &navail, NULL);
            static VkExtensionProperties avail[256];
            if (navail > 256) navail = 256;
            if (p_vkEnumerateDeviceExtensionProperties) p_vkEnumerateDeviceExtensionProperties(phys, NULL, &navail, avail);
            for (unsigned wi = 0; wi < sizeof(wanted) / sizeof(wanted[0]); wi++) {
                for (uint32_t ai = 0; ai < navail; ai++) {
                    if (strcmp(avail[ai].extensionName, wanted[wi]) == 0) { dexts[ndext++] = wanted[wi]; break; }
                }
            }
        }
        VkDeviceCreateInfo dci = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, NULL, 0, 1, &qci, 0, NULL, ndext, dexts, &f2.features };
        dci.pNext = &bda;
        cur_test = 10; CURNAME = "device";
        VkResult r = p_vkCreateDevice(phys, &dci, NULL, &dev);
        if (r != VK_SUCCESS) {
            /* retry without optional features */
            VkDeviceCreateInfo d2 = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, NULL, 0, 1, &qci, 0, NULL, 0, NULL, NULL };
            r = p_vkCreateDevice(phys, &d2, NULL, &dev);
            if (r != VK_SUCCESS) { fail_line(10, CURNAME, r); return; }
        }
        p_vkGetDeviceQueue(dev, 0, 0, &queue);
        /* device-level entry points may only exist via the dispatch table */
        {
            const char *names[] = {
                "vkCreateBuffer", "vkDestroyBuffer", "vkGetBufferMemoryRequirements",
                "vkCreateImage", "vkDestroyImage", "vkGetImageMemoryRequirements",
                "vkBindBufferMemory", "vkBindImageMemory", "vkAllocateMemory", "vkFreeMemory",
                "vkMapMemory", "vkUnmapMemory", "vkInvalidateMappedMemoryRanges",
                "vkCreateImageView", "vkDestroyImageView", "vkCreateShaderModule", "vkDestroyShaderModule",
                "vkCreateRenderPass", "vkDestroyRenderPass", "vkCreateFramebuffer", "vkDestroyFramebuffer",
                "vkCreateCommandPool", "vkDestroyCommandPool", "vkAllocateCommandBuffers", "vkFreeCommandBuffers",
                "vkBeginCommandBuffer", "vkEndCommandBuffer", "vkResetCommandBuffer",
                "vkCreateFence", "vkDestroyFence", "vkWaitForFences", "vkResetFences",
                "vkQueueSubmit", "vkQueueWaitIdle",
                "vkCreateGraphicsPipelines", "vkCreateComputePipelines", "vkDestroyPipeline",
                "vkCreatePipelineLayout", "vkDestroyPipelineLayout",
                "vkCreateDescriptorSetLayout", "vkDestroyDescriptorSetLayout",
                "vkCreateDescriptorPool", "vkDestroyDescriptorPool",
                "vkAllocateDescriptorSets", "vkFreeDescriptorSets", "vkUpdateDescriptorSets",
                "vkCreateSampler", "vkDestroySampler", "vkGetBufferDeviceAddress",
                "vkCreateAccelerationStructureKHR", "vkDestroyAccelerationStructureKHR",
                "vkGetAccelerationStructureBuildSizesKHR", "vkCmdBuildAccelerationStructuresKHR",
                "vkGetAccelerationStructureDeviceAddressKHR",
                "vkCreateRayTracingPipelinesKHR", "vkGetRayTracingShaderGroupHandlesKHR",
                "vkCmdTraceRaysKHR", "vkCmdDrawMeshTasksEXT",
                "vkCmdBeginRenderPass", "vkCmdEndRenderPass", "vkCmdNextSubpass",
                "vkCmdBindPipeline", "vkCmdBindDescriptorSets", "vkCmdPushConstants",
                "vkCmdBindVertexBuffers", "vkCmdDraw", "vkCmdDispatch",
                "vkCmdCopyBuffer", "vkCmdCopyBufferToImage", "vkCmdCopyImageToBuffer",
                "vkCmdPipelineBarrier",
                "vkCmdFillBuffer", "vkCmdBindIndexBuffer", "vkCmdDrawIndexed", "vkCmdSetScissor",
                "vkCmdBeginRendering", "vkCmdEndRendering", "vkCmdExecuteCommands",
                "vkCreateSemaphore", "vkSignalSemaphore", "vkGetSemaphoreCounterValue",
                "vkCreateQueryPool", "vkCmdResetQueryPool", "vkCmdWriteTimestamp", "vkGetQueryPoolResults",
                "vkGetFenceStatus",
                "vkCmdDrawIndirect", "vkCmdDrawIndirectCount", "vkCmdDrawIndexedIndirectCount",
                "vkCreateEvent", "vkCmdSetEvent", "vkGetEventStatus",
                "vkQueueSubmit2",
                "vkCmdBeginQuery", "vkCmdEndQuery", "vkCreateBufferView", "vkCmdResetEvent",
                "vkCmdBlitImage", "vkCmdResolveImage", "vkCmdCopyImage",
                "vkCmdClearColorImage", "vkCmdClearDepthStencilImage",
                "vkCmdBeginConditionalRenderingEXT", "vkCmdEndConditionalRenderingEXT",
                "vkCmdPushDescriptorSetKHR",
                "vkCmdBindTransformFeedbackBuffersEXT", "vkCmdBeginTransformFeedbackEXT", "vkCmdEndTransformFeedbackEXT",
                "vkCmdDispatchIndirect",
            };
            void **slots[] = {
                (void **)&p_vkCreateBuffer, (void **)&p_vkDestroyBuffer, (void **)&p_vkGetBufferMemoryRequirements,
                (void **)&p_vkCreateImage, (void **)&p_vkDestroyImage, (void **)&p_vkGetImageMemoryRequirements,
                (void **)&p_vkBindBufferMemory, (void **)&p_vkBindImageMemory, (void **)&p_vkAllocateMemory, (void **)&p_vkFreeMemory,
                (void **)&p_vkMapMemory, (void **)&p_vkUnmapMemory, (void **)&p_vkInvalidateMappedMemoryRanges,
                (void **)&p_vkCreateImageView, (void **)&p_vkDestroyImageView, (void **)&p_vkCreateShaderModule, (void **)&p_vkDestroyShaderModule,
                (void **)&p_vkCreateRenderPass, (void **)&p_vkDestroyRenderPass, (void **)&p_vkCreateFramebuffer, (void **)&p_vkDestroyFramebuffer,
                (void **)&p_vkCreateCommandPool, (void **)&p_vkDestroyCommandPool, (void **)&p_vkAllocateCommandBuffers, (void **)&p_vkFreeCommandBuffers,
                (void **)&p_vkBeginCommandBuffer, (void **)&p_vkEndCommandBuffer, (void **)&p_vkResetCommandBuffer,
                (void **)&p_vkCreateFence, (void **)&p_vkDestroyFence, (void **)&p_vkWaitForFences, (void **)&p_vkResetFences,
                (void **)&p_vkQueueSubmit, (void **)&p_vkQueueWaitIdle,
                (void **)&p_vkCreateGraphicsPipelines, (void **)&p_vkCreateComputePipelines, (void **)&p_vkDestroyPipeline,
                (void **)&p_vkCreatePipelineLayout, (void **)&p_vkDestroyPipelineLayout,
                (void **)&p_vkCreateDescriptorSetLayout, (void **)&p_vkDestroyDescriptorSetLayout,
                (void **)&p_vkCreateDescriptorPool, (void **)&p_vkDestroyDescriptorPool,
                (void **)&p_vkAllocateDescriptorSets, (void **)&p_vkFreeDescriptorSets, (void **)&p_vkUpdateDescriptorSets,
                (void **)&p_vkCreateSampler, (void **)&p_vkDestroySampler, (void **)&p_vkGetBufferDeviceAddress,
                (void **)&p_vkCreateAccelerationStructureKHR, (void **)&p_vkDestroyAccelerationStructureKHR,
                (void **)&p_vkGetAccelerationStructureBuildSizesKHR, (void **)&p_vkCmdBuildAccelerationStructuresKHR,
                (void **)&p_vkGetAccelerationStructureDeviceAddressKHR,
                (void **)&p_vkCreateRayTracingPipelinesKHR, (void **)&p_vkGetRayTracingShaderGroupHandlesKHR,
                (void **)&p_vkCmdTraceRaysKHR, (void **)&p_vkCmdDrawMeshTasksEXT,
                (void **)&p_vkCmdBeginRenderPass, (void **)&p_vkCmdEndRenderPass, (void **)&p_vkCmdNextSubpass,
                (void **)&p_vkCmdBindPipeline, (void **)&p_vkCmdBindDescriptorSets, (void **)&p_vkCmdPushConstants,
                (void **)&p_vkCmdBindVertexBuffers, (void **)&p_vkCmdDraw, (void **)&p_vkCmdDispatch,
                (void **)&p_vkCmdCopyBuffer, (void **)&p_vkCmdCopyBufferToImage, (void **)&p_vkCmdCopyImageToBuffer,
                (void **)&p_vkCmdPipelineBarrier,
                (void **)&p_vkCmdFillBuffer, (void **)&p_vkCmdBindIndexBuffer, (void **)&p_vkCmdDrawIndexed, (void **)&p_vkCmdSetScissor,
                (void **)&p_vkCmdBeginRendering, (void **)&p_vkCmdEndRendering, (void **)&p_vkCmdExecuteCommands,
                (void **)&p_vkCreateSemaphore, (void **)&p_vkSignalSemaphore, (void **)&p_vkGetSemaphoreCounterValue,
                (void **)&p_vkCreateQueryPool, (void **)&p_vkCmdResetQueryPool, (void **)&p_vkCmdWriteTimestamp, (void **)&p_vkGetQueryPoolResults,
                (void **)&p_vkGetFenceStatus,
                (void **)&p_vkCmdDrawIndirect, (void **)&p_vkCmdDrawIndirectCount, (void **)&p_vkCmdDrawIndexedIndirectCount,
                (void **)&p_vkCreateEvent, (void **)&p_vkCmdSetEvent, (void **)&p_vkGetEventStatus,
                (void **)&p_vkQueueSubmit2,
                (void **)&p_vkCmdBeginQuery, (void **)&p_vkCmdEndQuery, (void **)&p_vkCreateBufferView, (void **)&p_vkCmdResetEvent,
                (void **)&p_vkCmdBlitImage, (void **)&p_vkCmdResolveImage, (void **)&p_vkCmdCopyImage,
                (void **)&p_vkCmdClearColorImage, (void **)&p_vkCmdClearDepthStencilImage,
                (void **)&p_vkCmdBeginConditionalRenderingEXT, (void **)&p_vkCmdEndConditionalRenderingEXT,
                (void **)&p_vkCmdPushDescriptorSetKHR,
                (void **)&p_vkCmdBindTransformFeedbackBuffersEXT, (void **)&p_vkCmdBeginTransformFeedbackEXT, (void **)&p_vkCmdEndTransformFeedbackEXT,
                (void **)&p_vkCmdDispatchIndirect,
            };
            for (unsigned i = 0; i < sizeof(names) / sizeof(names[0]); i++) {
                if (!*slots[i] && p_vkGetDeviceProcAddr)
                    *slots[i] = (void *)p_vkGetDeviceProcAddr(dev, names[i]);
            }
        }
    }
    VkCommandPoolCreateInfo pci = { VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, NULL, VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, 0 };
    cur_test = 10; CURNAME = "pool";
    CHK(p_vkCreateCommandPool(dev, &pci, NULL, &pool));
    VkFenceCreateInfo fci0 = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, NULL, 0 };
    CHK(p_vkCreateFence(dev, &fci0, NULL, &fence));

    /* 10 buffer requirements */
    cur_test = 10; CURNAME = "buffer_req";
    {
        VkBufferCreateInfo ci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, NULL, 0, 100, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_SHARING_MODE_EXCLUSIVE, 0, NULL };
        VkBuffer b = VK_NULL_HANDLE;
        CHK(p_vkCreateBuffer(dev, &ci, NULL, &b));
        VkMemoryRequirements req;
        p_vkGetBufferMemoryRequirements(dev, b, &req);
        linelen = 0; lb_u32((uint32_t)req.size); emit_line(10, "buffer_req_size");
    }
    /* 11 map pattern */
    cur_test = 11; CURNAME = "map_pattern";
    {
        Buf b;
        if (make_buf(16, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(11, "map_pattern"); return; }
        uint32_t *p = (uint32_t *)b.va;
        p[0] = 0x11223344u;
        xunmap(b.mem);
        void *p2 = xmap(b.mem, 0, 16);
        uint32_t v = p2 ? *(uint32_t *)p2 : 0;
        linelen = 0; lb_hex8(v); emit_line(11, "map_pattern");
    }
    /* shared pipeline layout with 64B push */
    VkPipelineLayout push_layout = make_layout(NULL, 64);

    /* 12 clear colour */
    cur_test = 12; CURNAME = "clear_color";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(12, "clear_color"); return; }
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 1, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdEndRenderPass(cmd);
        uint32_t nb = 0;
        /* copy before submit: re-record with copy in same cmd */
        VkBuffer rbbuf;
        VkBufferCreateInfo ci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, NULL, 0, 64ull * 64 * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_SHARING_MODE_EXCLUSIVE, 0, NULL };
        p_vkCreateBuffer(dev, &ci, NULL, &rbbuf);
        VkMemoryRequirements req;
        p_vkGetBufferMemoryRequirements(dev, rbbuf, &req);
        uint32_t ti = find_mem_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
        VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, req.size, ti };
        VkDeviceMemory rmem = VK_NULL_HANDLE;
        p_vkAllocateMemory(dev, &ai, NULL, &rmem);
        p_vkBindBufferMemory(dev, rbbuf, rmem, 0);
        barrier_image(cmd, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 64, 64, 1 } };
        p_vkCmdCopyImageToBuffer(cmd, tg.color, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, rbbuf, 1, &region);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, rmem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        void *va = xmap(rmem, 0, 64ull * 64 * 4);
        const unsigned char *px = (const unsigned char *)va;
        linelen = 0;
        for (int i = 0; i < 4; i++) { const char *h = "0123456789abcdef"; lb_ch(h[px[i] >> 4]); lb_ch(h[px[i] & 15]); }
        emit_line(12, "clear_color");
        (void)nb;
    }
    /* helpers for vertex-driven draws */
    /* 13 solid triangle (all verts red) */
    cur_test = 13; CURNAME = "solid_triangle";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(13, "solid_triangle"); return; }
        VkShaderModule vs = make_shader(TRI_VERT, WORDS(TRI_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 2);
        static const float verts[] = { -0.8f,-0.8f,0, 1,0,0,  0.8f,-0.8f,0, 1,0,0,  0,0.8f,0, 1,0,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(13, "solid_triangle"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        float mvp[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, mvp, 64, vb.buf, 3, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        const char *h = "0123456789abcdef";
        lb_ch(h[px[2] >> 4]); lb_ch(h[px[2] & 15]); lb_ch(h[px[1] >> 4]); lb_ch(h[px[1] & 15]); lb_ch(h[px[0] >> 4]); lb_ch(h[px[0] & 15]);
        emit_line(13, "solid_triangle");
    }
    /* 14 push-constant colour */
    cur_test = 14; CURNAME = "push_color";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(14, "push_color"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(14, "push_color"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        float col[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 3, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        const char *h = "0123456789abcdef";
        lb_ch(h[px[2] >> 4]); lb_ch(h[px[2] & 15]); lb_ch(h[px[1] >> 4]); lb_ch(h[px[1] & 15]); lb_ch(h[px[0] >> 4]); lb_ch(h[px[0] & 15]);
        emit_line(14, "push_color");
    }
    /* 15 compute i*i sum */
    cur_test = 15; CURNAME = "compute";
    {
        Buf b;
        if (make_buf(16 * 4, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(15, "compute"); return; }
        fill_buf_floats(&b, (const float[]){0}, 0);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(COMP, WORDS(COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        float *p = (float *)b.va;
        uint32_t sum = 0;
        for (int i = 0; i < 16; i++) sum += (uint32_t)(p[i] + 0.5f);
        linelen = 0; lb_u32(sum); emit_line(15, "compute");
    }
    /* 16 texture quadrants */
    cur_test = 16; CURNAME = "texture";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(16, "texture"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        /* upload texels via a staging buffer copy */
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        Buf sb;
        if (make_buf(16, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &sb) != 0) { lb("FAILMAKE"); emit_line(16, "texture"); return; }
        memcpy(sb.va, texels, 16);
        xunmap(sb.mem);
        {
            VkCommandBuffer cmd = fresh_cmd();
            VkImageMemoryBarrier bar = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, tex, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 } };
            p_vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &bar);
            VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
            p_vkCmdCopyBufferToImage(cmd, sb.buf, tex, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
            VkImageMemoryBarrier bar2 = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, VK_ACCESS_TRANSFER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, tex, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 } };
            p_vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 0, NULL, 0, NULL, 1, &bar2);
            submit_wait(cmd);
        }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(TEX_FRAG, WORDS(TEX_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(16, "texture"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        const char *h = "0123456789abcdef";
        linelen = 0;
        const int pts[4][2] = { { 16, 16 }, { 48, 16 }, { 16, 48 }, { 48, 48 } };
        for (int k = 0; k < 4; k++) {
            const unsigned char *px = base + (pts[k][1] * 64 + pts[k][0]) * 4;
            if (k) lb_ch(',');
            lb_ch(h[px[2] >> 4]); lb_ch(h[px[2] & 15]); lb_ch(h[px[1] >> 4]); lb_ch(h[px[1] & 15]); lb_ch(h[px[0] >> 4]); lb_ch(h[px[0] & 15]);
        }
        emit_line(16, "texture");
    }
    /* 17 fragdepth */
    cur_test = 17; CURNAME = "fragdepth";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, VK_FORMAT_D32_SFLOAT) != 0) { lb("FAILMAKE"); emit_line(17, "fragdepth"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MSDEPTH_FRAG, WORDS(MSDEPTH_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 2, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(17, "fragdepth"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 3, 0, 0, 0, 1.0f);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.depth, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, &nb);
        float d = *(const float *)((const unsigned char *)va + (16 * 64 + 16) * 4);
        linelen = 0; lb_fixed3(d); emit_line(17, "fragdepth");
    }
    /* 18 derivative */
    cur_test = 18; CURNAME = "derivative";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(18, "derivative"); return; }
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(DERIV_FRAG, WORDS(DERIV_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(18, "derivative"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, NULL, 0, vb.buf, 3, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2]); emit_line(18, "derivative");
    }
    /* 19 wide line */
    cur_test = 19; CURNAME = "wide_line";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(19, "wide_line"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_LINE_LIST, 5.0f, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,0,0, 1,0,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(19, "wide_line"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 2, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        int on = base[(33 * 64 + 32) * 4 + 2] > 200 ? 1 : 0;
        int off = base[(40 * 64 + 32) * 4 + 2] > 200 ? 1 : 0;
        linelen = 0; lb_u32((uint32_t)on); lb_ch(','); lb_u32((uint32_t)off); emit_line(19, "wide_line");
    }
    /* 20 large point */
    cur_test = 20; CURNAME = "point_size";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(20, "point_size"); return; }
        VkShaderModule vs = make_shader(PT_VERT, WORDS(PT_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        /* pt.vert writes vColor; use push frag by feeding push colour instead: use GS_FRAG? MS_FRAG uses push only. */
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_POINT_LIST, 1, 1, 0, binds, 1, attrs, 2);
        static const float verts[] = { 0,0,0, 0,1,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(20, "point_size"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        float col[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 1, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        int in = base[(35 * 64 + 35) * 4 + 1] > 200 ? 1 : 0;
        int out = base[(40 * 64 + 40) * 4 + 1] > 200 ? 1 : 0;
        linelen = 0; lb_u32((uint32_t)in); lb_ch(','); lb_u32((uint32_t)out); emit_line(20, "point_size");
    }
    /* 21 MSAA resolve classification */
    cur_test = 21; CURNAME = "msaa_resolve";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 4, 0) != 0) { lb("FAILMAKE"); emit_line(21, "msaa_resolve"); return; }
        VkShaderModule vs = make_shader(TRI_VERT, WORDS(TRI_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 4, 0, binds, 1, attrs, 2);
        static const float verts[] = { -1,-1,0, 1,0,0,  1,-1,0, 1,0,0,  -1,1,0, 1,0,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(21, "msaa_resolve"); return; }
        memcpy(vb.va, verts, sizeof verts);
        xunmap(vb.mem);
        float mvp[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, mvp, 64, vb.buf, 3, 0, 0, 1, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.resolve, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (31 * 64 + 32) * 4;
        int r = px[2], b = px[0];
        linelen = 0;
        lb(r > 200 && b < 60 ? "R" : (b > 200 && r < 60 ? "B" : "M"));
        emit_line(21, "msaa_resolve");
    }
    /* 22 ray query */
    cur_test = 22; CURNAME = "ray_query";
    {
        /* vertex buffer */
        Buf vbuf;
        if (make_buf(36, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &vbuf) != 0) { lb("FAILMAKE"); emit_line(22, "ray_query"); return; }
        static const float tri[] = { -1,-1,0, 1,-1,0, 0,1,0 };
        memcpy(vbuf.va, tri, sizeof tri);
        xunmap(vbuf.mem);
        VkBufferDeviceAddressInfo bai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, vbuf.buf };
        VkDeviceAddress vaddr = p_vkGetBufferDeviceAddress(dev, &bai);
        /* BLAS geometry */
        VkAccelerationStructureGeometryTrianglesDataKHR tris;
        memset(&tris, 0, sizeof tris);
        tris.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR;
        tris.vertexFormat = VK_FORMAT_R32G32B32_SFLOAT;
        tris.vertexData.deviceAddress = vaddr;
        tris.vertexStride = 12;
        tris.maxVertex = 2;
        tris.indexType = VK_INDEX_TYPE_NONE_KHR;
        VkAccelerationStructureGeometryKHR geom;
        memset(&geom, 0, sizeof geom);
        geom.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR;
        geom.geometryType = VK_GEOMETRY_TYPE_TRIANGLES_KHR;
        geom.geometry.triangles = tris;
        geom.flags = VK_GEOMETRY_OPAQUE_BIT_KHR;
        VkAccelerationStructureBuildRangeInfoKHR range = { 1, 0, 0, 0 };
        const VkAccelerationStructureBuildRangeInfoKHR *ranges[] = { &range };
        VkAccelerationStructureBuildGeometryInfoKHR bgi = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR, NULL, VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR, 0, VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR, VK_NULL_HANDLE, VK_NULL_HANDLE, 1, &geom, NULL, { 0 } };
        VkAccelerationStructureBuildSizesInfoKHR sizes = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR, NULL, 0, 0, 0 };
        uint32_t counts[1] = { 1 };
        if (p_vkGetAccelerationStructureBuildSizesKHR)
            p_vkGetAccelerationStructureBuildSizesKHR(dev, VK_ACCELERATION_STRUCTURE_BUILD_TYPE_HOST_KHR, &bgi, counts, &sizes);
        uint64_t as_size = sizes.accelerationStructureSize ? sizes.accelerationStructureSize : 8192;
        uint64_t scratch_size = sizes.buildScratchSize > 65536 ? sizes.buildScratchSize : 65536;
        Buf scratch, dstbuf, ibuf;
        if (make_buf(scratch_size, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &scratch) != 0 ||
            make_buf(as_size > 8192 ? as_size : 8192, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &dstbuf) != 0 ||
            make_buf(64, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &ibuf) != 0) { lb("FAILMAKE"); emit_line(22, "ray_query"); return; }
        VkAccelerationStructureCreateInfoKHR cci = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR, NULL, 0, dstbuf.buf, 0, as_size, VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR, 0 };
        VkAccelerationStructureKHR blas = VK_NULL_HANDLE;
        CHK(p_vkCreateAccelerationStructureKHR(dev, &cci, NULL, &blas));
        VkBufferDeviceAddressInfo sai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, scratch.buf };
        bgi.dstAccelerationStructure = blas;
        bgi.scratchData.deviceAddress = p_vkGetBufferDeviceAddress(dev, &sai);
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBuildAccelerationStructuresKHR(cmd, 1, &bgi, ranges);
        submit_wait(cmd);
        VkAccelerationStructureDeviceAddressInfoKHR dai = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR, NULL, blas };
        uint64_t blas_addr = p_vkGetAccelerationStructureDeviceAddressKHR(dev, &dai);
        /* instance: identity transform */
        float *ip = (float *)ibuf.va;
        for (int i = 0; i < 12; i++) ip[i] = 0;
        ip[0] = ip[5] = ip[10] = 1.0f;
        uint32_t *packed = (uint32_t *)(ip + 12);
        packed[0] = 42u | (0xffu << 24);
        packed[1] = 0;
        memcpy(packed + 2, &blas_addr, 8);
        xunmap(ibuf.mem);
        VkAccelerationStructureGeometryInstancesDataKHR inst_data;
        memset(&inst_data, 0, sizeof inst_data);
        inst_data.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_INSTANCES_DATA_KHR;
        VkBufferDeviceAddressInfo iai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, ibuf.buf };
        inst_data.data.deviceAddress = p_vkGetBufferDeviceAddress(dev, &iai);
        VkAccelerationStructureGeometryKHR tgeom;
        memset(&tgeom, 0, sizeof tgeom);
        tgeom.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR;
        tgeom.geometryType = VK_GEOMETRY_TYPE_INSTANCES_KHR;
        tgeom.geometry.instances = inst_data;
        VkAccelerationStructureBuildGeometryInfoKHR tbgi = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR, NULL, VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR, 0, VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR, VK_NULL_HANDLE, VK_NULL_HANDLE, 1, &tgeom, NULL, { 0 } };
        VkAccelerationStructureBuildSizesInfoKHR tsizes = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR, NULL, 0, 0, 0 };
        if (p_vkGetAccelerationStructureBuildSizesKHR)
            p_vkGetAccelerationStructureBuildSizesKHR(dev, VK_ACCELERATION_STRUCTURE_BUILD_TYPE_HOST_KHR, &tbgi, counts, &tsizes);
        uint64_t tas_size = tsizes.accelerationStructureSize ? tsizes.accelerationStructureSize : 8192;
        uint64_t tscratch_size = tsizes.buildScratchSize > scratch_size ? tsizes.buildScratchSize : scratch_size;
        Buf tdst, tscratch;
        if (make_buf(tscratch_size, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &tscratch) != 0 ||
            make_buf(tas_size > 8192 ? tas_size : 8192, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &tdst) != 0) { lb("FAILMAKE"); emit_line(22, "ray_query"); return; }
        VkAccelerationStructureCreateInfoKHR tcci = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR, NULL, 0, tdst.buf, 0, tas_size, VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR, 0 };
        VkAccelerationStructureKHR tlas = VK_NULL_HANDLE;
        CHK(p_vkCreateAccelerationStructureKHR(dev, &tcci, NULL, &tlas));
        VkBufferDeviceAddressInfo tsai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, tscratch.buf };
        tbgi.dstAccelerationStructure = tlas;
        tbgi.scratchData.deviceAddress = p_vkGetBufferDeviceAddress(dev, &tsai);
        cmd = fresh_cmd();
        p_vkCmdBuildAccelerationStructuresKHR(cmd, 1, &tbgi, ranges);
        submit_wait(cmd);
        /* descriptor: accel binding0 + storage binding1 */
        Buf vals;
        if (make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &vals) != 0) { lb("FAILMAKE"); emit_line(22, "ray_query"); return; }
        VkDescriptorSetLayoutBinding dbs[2] = {
            { 0, VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
            { 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
        };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 2, dbs };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz[2] = { { VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR, 1 }, { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 } };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 2, psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai2, &dset));
        VkWriteDescriptorSetAccelerationStructureKHR aw = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET_ACCELERATION_STRUCTURE_KHR, NULL, 1, &tlas };
        VkWriteDescriptorSet wr0 = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, &aw, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR, NULL, NULL, NULL };
        VkDescriptorBufferInfo bi2 = { vals.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr1 = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 1, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        VkWriteDescriptorSet wrs[2] = { wr0, wr1 };
        p_vkUpdateDescriptorSets(dev, 2, wrs, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 32);
        VkShaderModule cs = make_shader(RAYQ, WORDS(RAYQ));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        float pushv[8] = { 0, 0, -5, 100, 0, 0, 1, 0 };
        cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 32, pushv);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range2 = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, vals.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range2);
        float *vp = (float *)vals.va;
        linelen = 0;
        lb_fixed3(vp[0]); lb_ch('/'); lb_fixed3(vp[2]); lb_ch('/'); lb_fixed3(vp[3]);
        emit_line(22, "ray_query");
    }
    /* 25 physical buffer dereference */
    cur_test = 25; CURNAME = "phys";
    {
        Buf b;
        if (make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(25, "phys"); return; }
        float *p = (float *)b.va;
        p[0] = 41.0f;
        VkBufferDeviceAddressInfo bai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, b.buf };
        uint64_t addr = p_vkGetBufferDeviceAddress(dev, &bai);
        VkShaderModule cs = make_shader(PHYS_COMP_SPIRV, WORDS(PHYS_COMP_SPIRV));
        VkPipelineLayout layout = make_layout(NULL, 8);
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 8, &addr);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        linelen = 0; lb_u32(addr ? 1u : 0u); lb_ch(','); lb_fixed3(p[0]);
        emit_line(25, "phys");
    }
    /* 26 buffer copy */
    cur_test = 26; CURNAME = "buffer_copy";
    {
        Buf src, dst;
        if (make_buf(64, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &src) != 0 ||
            make_buf(64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &dst) != 0) { lb("FAILMAKE"); emit_line(26, "buffer_copy"); return; }
        unsigned char *sp = (unsigned char *)src.va;
        for (int i = 0; i < 64; i++) sp[i] = (unsigned char)(i * 7 + 1);
        xunmap(src.mem);
        VkBufferCopy region = { 0, 0, 64 };
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdCopyBuffer(cmd, src.buf, dst.buf, 1, &region);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, dst.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const unsigned char *dp = (const unsigned char *)dst.va;
        uint32_t sum = 0;
        for (int i = 0; i < 64; i++) sum += dp[i];
        linelen = 0; lb_hex8(*(const uint32_t *)dp); lb_ch(','); lb_u32(sum);
        emit_line(26, "buffer_copy");
    }
    /* 27 fill buffer */
    cur_test = 27; CURNAME = "fill_buffer";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(27, "fill_buffer"); return; }
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdFillBuffer(cmd, b.buf, 0, 64, 0xA1B2C3D4u);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)b.va;
        linelen = 0; lb_hex8(p[0]); lb_ch(','); lb_hex8(p[15]);
        emit_line(27, "fill_buffer");
    }
    /* 28 indexed draw */
    cur_test = 28; CURNAME = "indexed_draw";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(28, "indexed_draw"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 1,-1,0, 1,1,0, -1,1,0 };
        static const uint16_t idx[] = { 0, 1, 2 };
        Buf vb, ib;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(sizeof idx, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, &ib) != 0) { lb("FAILMAKE"); emit_line(28, "indexed_draw"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        memcpy(ib.va, idx, sizeof idx); xunmap(ib.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdBindIndexBuffer(cmd, ib.buf, 0, VK_INDEX_TYPE_UINT16);
        p_vkCmdDrawIndexed(cmd, 3, 1, 0, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (16 * 64 + 48) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(28, "indexed_draw");
    }
    /* 29 instanced draw */
    cur_test = 29; CURNAME = "instanced";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(29, "instanced"); return; }
        VkShaderModule vs = make_shader(INST_VERT, WORDS(INST_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 2);
        static const float verts[] = { -1,-1,0, 1,0,0, 3,-1,0, 1,0,0, -1,3,0, 1,0,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(29, "instanced"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 2, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        int l = base[(32 * 64 + 8) * 4 + 2] > 200 ? 1 : 0;
        int m = base[(32 * 64 + 40) * 4 + 2] > 200 ? 1 : 0;
        int r = base[(32 * 64 + 56) * 4 + 2] > 200 ? 1 : 0;
        linelen = 0; lb_u32(l); lb_ch(','); lb_u32(m); lb_ch(','); lb_u32(r);
        emit_line(29, "instanced");
    }
    /* 30 geometry shader point->triangle */
    cur_test = 30; CURNAME = "geom_shader";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(30, "geom_shader"); return; }
        VkShaderModule vs = make_shader(GS_VERT, WORDS(GS_VERT));
        VkShaderModule gs = make_shader(GS_GEOM, WORDS(GS_GEOM));
        VkShaderModule fs = make_shader(GS_FRAG, WORDS(GS_FRAG));
        VkPipelineShaderStageCreateInfo stages[3] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_GEOMETRY_BIT, gs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 2, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_POINT_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 3, stages, &vi, &ia, NULL, &vps, &rz, &ms, NULL, &cb, NULL, push_layout, tg.rp, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(30, "geom_shader"); return; }
        static const float verts[] = { 0,0,0, 0,1,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(30, "geom_shader"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 1, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(30, "geom_shader");
    }
    /* 31 tessellation quad */
    cur_test = 31; CURNAME = "tessellation";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(31, "tessellation"); return; }
        VkShaderModule vs = make_shader(TESS_VERT, WORDS(TESS_VERT));
        VkShaderModule tcs = make_shader(QUAD_TESC, WORDS(QUAD_TESC));
        VkShaderModule tes = make_shader(QUAD_TESE, WORDS(QUAD_TESE));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkPipelineShaderStageCreateInfo stages[4] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT, tcs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT, tes, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 2, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_PATCH_LIST, VK_FALSE };
        VkPipelineTessellationStateCreateInfo tess = { VK_STRUCTURE_TYPE_PIPELINE_TESSELLATION_STATE_CREATE_INFO, NULL, 0, 4 };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 4, stages, &vi, &ia, &tess, &vps, &rz, &ms, NULL, &cb, NULL, push_layout, tg.rp, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(31, "tessellation"); return; }
        static const float verts[] = { -1,-1,0, 1,0,0, 1,-1,0, 1,0,0, -1,1,0, 1,0,0, 1,1,0, 1,0,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(31, "tessellation"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 4, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] >> 5); emit_line(31, "tessellation");
    }
    /* 32 depth ordering */
    cur_test = 32; CURNAME = "depth_order";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, VK_FORMAT_D32_SFLOAT) != 0) { lb("FAILMAKE"); emit_line(32, "depth_order"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pnear = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 3, binds, 1, attrs, 1);
        VkPipeline pfar = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 3, binds, 1, attrs, 1);
        static const float vnear[] = { -1,-1,0.25f, 3,-1,0.25f, -1,3,0.25f };
        static const float vfar[] = { -1,-1,0.5f, 3,-1,0.5f, -1,3,0.5f };
        Buf vbn, vbf;
        if (make_buf(sizeof vnear, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vbn) != 0 ||
            make_buf(sizeof vfar, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vbf) != 0) { lb("FAILMAKE"); emit_line(32, "depth_order"); return; }
        memcpy(vbn.va, vnear, sizeof vnear); xunmap(vbn.mem);
        memcpy(vbf.va, vfar, sizeof vfar); xunmap(vbf.mem);
        float green[4] = { 0, 1, 0, 1 }, red[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        clears[1].depthStencil.depth = 1.0f;
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkDeviceSize off = 0;
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pnear);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vbn.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pfar);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vbf.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(32, "depth_order");
    }
    /* 33 stencil replace/equal */
    cur_test = 33; CURNAME = "stencil";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, VK_FORMAT_D24_UNORM_S8_UINT) != 0) { lb("FAILMAKE"); emit_line(33, "stencil"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_stencil_mode = 1; gfx_stencil_ref = 5;
        VkPipeline pwrite = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 1, binds, 1, attrs, 1);
        gfx_stencil_mode = 2;
        VkPipeline pequal = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 1, binds, 1, attrs, 1);
        gfx_stencil_mode = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(33, "stencil"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 }, green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        clears[1].depthStencil.depth = 1.0f;
        clears[1].depthStencil.stencil = 0;
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkDeviceSize off = 0;
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pwrite);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pequal);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(33, "stencil");
    }
    /* 34 alpha blend */
    cur_test = 34; CURNAME = "blend";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(34, "blend"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_blend = 1;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        gfx_blend = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(34, "blend"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 0.5f };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 3, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2]); emit_line(34, "blend");
    }
    /* 35 dynamic scissor */
    cur_test = 35; CURNAME = "scissor";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(35, "scissor"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_dyn_scissor = 1;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        gfx_dyn_scissor = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(35, "scissor"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 32, 64 } };
        p_vkCmdSetViewport(cmd, 0, 1, &vp);
        p_vkCmdSetScissor(cmd, 0, 1, &sc);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(35, "scissor");
    }
    /* 36 dynamic rendering */
    cur_test = 36; CURNAME = "dyn_rendering";
    {
        VkImage img = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageView view = make_view(img, VK_FORMAT_B8G8R8A8_UNORM);
        if (!img || !view) { lb("FAILMAKE"); emit_line(36, "dyn_rendering"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 1, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkFormat fmt = VK_FORMAT_B8G8R8A8_UNORM;
        VkPipelineRenderingCreateInfoKHR pri = { VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO_KHR, NULL, 0, 1, &fmt, VK_FORMAT_UNDEFINED };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, &pri, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, NULL, &cb, NULL, push_layout, VK_NULL_HANDLE, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(36, "dyn_rendering"); return; }
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(36, "dyn_rendering"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderingAttachmentInfoKHR att = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, view, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, clear };
        VkRenderingInfoKHR ri = { VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att, NULL, NULL };
        p_vkCmdBeginRendering(cmd, &ri);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(36, "dyn_rendering");
    }
    /* 37 secondary command buffer */
    cur_test = 37; CURNAME = "secondary";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(37, "secondary"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(37, "secondary"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer sec = VK_NULL_HANDLE;
        {
            VkCommandBufferAllocateInfo ai = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, NULL, pool, VK_COMMAND_BUFFER_LEVEL_SECONDARY, 1 };
            CHK(p_vkAllocateCommandBuffers(dev, &ai, &sec));
            VkCommandBufferInheritanceInfo inh = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_INHERITANCE_INFO, NULL, tg.rp, 0, tg.fb, VK_FALSE, 0, 0 };
            VkCommandBufferBeginInfo bi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, &inh, 0, NULL };
            CHK(p_vkBeginCommandBuffer(sec, &bi));
            float col[4] = { 1, 0, 0, 1 };
            p_vkCmdBindPipeline(sec, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
            p_vkCmdPushConstants(sec, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
            VkDeviceSize off = 0;
            p_vkCmdBindVertexBuffers(sec, 0, 1, &vb.buf, &off);
            p_vkCmdDraw(sec, 3, 1, 0, 0);
            CHK(p_vkEndCommandBuffer(sec));
        }
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdExecuteCommands(cmd, 1, &sec);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(37, "secondary");
    }
    /* 38 timeline semaphore */
    cur_test = 38; CURNAME = "timeline_sem";
    {
        VkSemaphoreTypeCreateInfo tci = { VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, NULL, VK_SEMAPHORE_TYPE_TIMELINE, 5 };
        VkSemaphoreCreateInfo sci = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &tci, 0 };
        VkSemaphore sem = VK_NULL_HANDLE;
        CHK(p_vkCreateSemaphore(dev, &sci, NULL, &sem));
        uint64_t before = 0;
        p_vkGetSemaphoreCounterValue(dev, sem, &before);
        VkSemaphoreSignalInfo ssi = { VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO, NULL, sem, 9 };
        CHK(p_vkSignalSemaphore(dev, &ssi));
        uint64_t after = 0;
        p_vkGetSemaphoreCounterValue(dev, sem, &after);
        linelen = 0;
        lb_u32((uint32_t)before); lb_ch(','); lb_u32((uint32_t)after);
        emit_line(38, "timeline_sem");
    }
    /* 39 fence status */
    cur_test = 39; CURNAME = "fence_status";
    {
        VkFenceCreateInfo fci = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, NULL, 0 };
        VkFence fn = VK_NULL_HANDLE;
        CHK(p_vkCreateFence(dev, &fci, NULL, &fn));
        VkResult st0 = p_vkGetFenceStatus(dev, fn);
        VkCommandBuffer cmd = fresh_cmd();
        p_vkEndCommandBuffer(cmd);
        VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO, NULL, 0, NULL, NULL, 1, &cmd, 0, NULL };
        CHK(p_vkQueueSubmit(queue, 1, &si, fn));
        p_vkQueueWaitIdle(queue);
        VkResult st1 = p_vkGetFenceStatus(dev, fn);
        p_vkFreeCommandBuffers(dev, pool, 1, &cmd);
        linelen = 0;
        lb_u32(st0 == VK_SUCCESS ? 1 : 0); lb_ch(','); lb_u32(st1 == VK_SUCCESS ? 1 : 0);
        emit_line(39, "fence_status");
    }
    /* 40 timestamp query */
    cur_test = 40; CURNAME = "timestamp";
    {
        VkQueryPoolCreateInfo qci = { VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO, NULL, 0, VK_QUERY_TYPE_TIMESTAMP, 1 };
        VkQueryPool qp = VK_NULL_HANDLE;
        CHK(p_vkCreateQueryPool(dev, &qci, NULL, &qp));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdResetQueryPool(cmd, qp, 0, 1);
        p_vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, qp, 0);
        submit_wait(cmd);
        uint64_t ts = 0;
        VkResult r = p_vkGetQueryPoolResults(dev, qp, 0, 1, 8, &ts, 8, 0);
        linelen = 0;
        lb_u32(r == VK_SUCCESS && ts > 0 ? 1 : 0);
        emit_line(40, "timestamp");
    }
    /* 41 uniform buffer */
    cur_test = 41; CURNAME = "uniform_buffer";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(41, "uniform_buffer"); return; }
        Buf ub;
        if (make_buf(80, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, &ub) != 0) { lb("FAILMAKE"); emit_line(41, "uniform_buffer"); return; }
        float *up = (float *)ub.va;
        for (int i = 0; i < 16; i++) up[i] = 0;
        up[0] = up[5] = up[10] = up[15] = 1.0f;
        up[16] = 0; up[17] = 1; up[18] = 0; up[19] = 1;
        xunmap(ub.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { ub.buf, 0, 80 };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(UBO_VERT, WORDS(UBO_VERT));
        VkShaderModule fs = make_shader(UBO_FRAG, WORDS(UBO_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(41, "uniform_buffer"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(41, "uniform_buffer");
    }
    /* 42 multiple render targets */
    cur_test = 42; CURNAME = "mrt";
    {
        VkImage i0 = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImage i1 = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!i0 || !i1) { lb("FAILMAKE"); emit_line(42, "mrt"); return; }
        VkImageView v0 = make_view(i0, VK_FORMAT_B8G8R8A8_UNORM);
        VkImageView v1 = make_view(i1, VK_FORMAT_B8G8R8A8_UNORM);
        VkAttachmentDescription atts[2];
        for (int a = 0; a < 2; a++)
            atts[a] = (VkAttachmentDescription){ 0, VK_FORMAT_B8G8R8A8_UNORM, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentReference refs[2] = { { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL }, { 1, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL } };
        VkSubpassDescription sub = { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 2, refs, NULL, NULL, 0, NULL };
        VkRenderPassCreateInfo rpci = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, 2, atts, 1, &sub, 0, NULL };
        VkRenderPass rp = VK_NULL_HANDLE;
        CHK(p_vkCreateRenderPass(dev, &rpci, NULL, &rp));
        VkImageView views[2] = { v0, v1 };
        VkFramebufferCreateInfo fci = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp, 2, views, 64, 64, 1 };
        VkFramebuffer fb = VK_NULL_HANDLE;
        CHK(p_vkCreateFramebuffer(dev, &fci, NULL, &fb));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MRT_FRAG, WORDS(MRT_FRAG));
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 1, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba[2] = {
            { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf },
            { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf },
        };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 2, ba, { 0, 0, 0, 0 } };
        VkPipelineLayout layout = make_layout(NULL, 0);
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, NULL, &cb, NULL, layout, rp, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(42, "mrt"); return; }
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(42, "mrt"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp, fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64;
        uint32_t nb = 0;
        void *va0 = copy_out(&tg, i0, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        void *va1 = copy_out(&tg, i1, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *p0 = (const unsigned char *)va0 + (32 * 64 + 32) * 4;
        const unsigned char *p1 = (const unsigned char *)va1 + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(p0[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(p1[1] > 200 ? 1 : 0);
        emit_line(42, "mrt");
    }
    /* 43 storage image store */
    cur_test = 43; CURNAME = "storage_image";
    {
        VkImage img = make_img(4, 4, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!img) { lb("FAILMAKE"); emit_line(43, "storage_image"); return; }
        VkImageView view = make_view(img, VK_FORMAT_R8G8B8A8_UNORM);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { VK_NULL_HANDLE, view, VK_IMAGE_LAYOUT_GENERAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(IMGSTORE_COMP, WORDS(IMGSTORE_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 4; tg.h = 4;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_GENERAL, &nb);
        const unsigned char *px = (const unsigned char *)va;
        linelen = 0;
        lb_u32(px[1] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[4] > 200 ? 1 : 0);
        emit_line(43, "storage_image");
    }
    /* 44 vertex buffer offset */
    cur_test = 44; CURNAME = "vb_offset";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(44, "vb_offset"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, -0.5f,-1,0, -1,-0.5f,0, -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(44, "vb_offset"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 36;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(44, "vb_offset");
    }
    /* 45 triangle strip */
    cur_test = 45; CURNAME = "strip";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(45, "strip"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 1,-1,0, -1,1,0, 1,1,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(45, "strip"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 4, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(45, "strip");
    }
    /* 46 QueueSubmit2 timeline chain */
    cur_test = 46; CURNAME = "sync2_chain";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(46, "sync2_chain"); return; }
        memset(b.va, 0, 64); xunmap(b.mem);
        VkSemaphoreTypeCreateInfo tci = { VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, NULL, VK_SEMAPHORE_TYPE_TIMELINE, 0 };
        VkSemaphoreCreateInfo sci = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &tci, 0 };
        VkSemaphore sem = VK_NULL_HANDLE;
        CHK(p_vkCreateSemaphore(dev, &sci, NULL, &sem));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(INCR_COMP, WORDS(INCR_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmds2[2];
        for (int step = 0; step < 2; step++) {
            VkCommandBuffer cmd = fresh_cmd();
            cmds2[step] = cmd;
            p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
            p_vkCmdDispatch(cmd, 1, 1, 1);
            CHK(p_vkEndCommandBuffer(cmd));
            VkCommandBufferSubmitInfo cbi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO, NULL, cmd, 0 };
            VkSemaphoreSubmitInfo sig = { VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, NULL, sem, (uint64_t)(7 + step), VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT };
            VkSemaphoreSubmitInfo wth = { VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, NULL, sem, 7, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT };
            VkSubmitInfo2 si2;
            memset(&si2, 0, sizeof si2);
            si2.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2;
            if (step == 0) {
                si2.commandBufferInfoCount = 1; si2.pCommandBufferInfos = &cbi;
                si2.signalSemaphoreInfoCount = 1; si2.pSignalSemaphoreInfos = &sig;
            } else {
                si2.waitSemaphoreInfoCount = 1; si2.pWaitSemaphoreInfos = &wth;
                si2.commandBufferInfoCount = 1; si2.pCommandBufferInfos = &cbi;
                si2.signalSemaphoreInfoCount = 1; si2.pSignalSemaphoreInfos = &sig;
            }
            CHK(p_vkQueueSubmit2(queue, 1, &si2, VK_NULL_HANDLE));
        }
        p_vkQueueWaitIdle(queue);
        p_vkFreeCommandBuffers(dev, pool, 2, cmds2);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        uint64_t semv = 0;
        p_vkGetSemaphoreCounterValue(dev, sem, &semv);
        const uint32_t *p = (const uint32_t *)b.va;
        linelen = 0; lb_u32(p[0]); lb_ch(','); lb_u32((uint32_t)semv);
        emit_line(46, "sync2_chain");
    }
    /* 47 indirect draw */
    cur_test = 47; CURNAME = "draw_indirect";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(47, "draw_indirect"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb, ib;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(16, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &ib) != 0) { lb("FAILMAKE"); emit_line(47, "draw_indirect"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        uint32_t *ip = (uint32_t *)ib.va;
        ip[0] = 3; ip[1] = 1; ip[2] = 0; ip[3] = 0;
        xunmap(ib.mem);
        float col[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDrawIndirect(cmd, ib.buf, 0, 1, 16);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(47, "draw_indirect");
    }
    /* 48 indirect count draw */
    cur_test = 48; CURNAME = "draw_indirect_count";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(48, "draw_indirect_count"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb, ib, cb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(16, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &ib) != 0 ||
            make_buf(4, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &cb) != 0) { lb("FAILMAKE"); emit_line(48, "draw_indirect_count"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        uint32_t *ip = (uint32_t *)ib.va;
        ip[0] = 3; ip[1] = 1; ip[2] = 0; ip[3] = 0;
        xunmap(ib.mem);
        *(uint32_t *)cb.va = 1;
        xunmap(cb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDrawIndirectCount(cmd, ib.buf, 0, cb.buf, 0, 4, 16);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(48, "draw_indirect_count");
    }
    /* 49 event set via command buffer */
    cur_test = 49; CURNAME = "event_set";
    {
        VkEventCreateInfo eci = { VK_STRUCTURE_TYPE_EVENT_CREATE_INFO, NULL, 0 };
        VkEvent ev = VK_NULL_HANDLE;
        CHK(p_vkCreateEvent(dev, &eci, NULL, &ev));
        VkResult st0 = p_vkGetEventStatus(dev, ev);
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdSetEvent(cmd, ev, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT);
        submit_wait(cmd);
        VkResult st1 = p_vkGetEventStatus(dev, ev);
        linelen = 0;
        lb_u32(st0 == VK_EVENT_SET ? 1 : 0); lb_ch(','); lb_u32(st1 == VK_EVENT_SET ? 1 : 0);
        emit_line(49, "event_set");
    }
    /* 50 dynamic viewport offset */
    cur_test = 50; CURNAME = "viewport_offset";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(50, "viewport_offset"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_dyn_scissor = 1;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        gfx_dyn_scissor = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(50, "viewport_offset"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkViewport vp = { 32, 0, 32, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        p_vkCmdSetViewport(cmd, 0, 1, &vp);
        p_vkCmdSetScissor(cmd, 0, 1, &sc);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(50, "viewport_offset");
    }
    /* 51 backface culling */
    cur_test = 51; CURNAME = "cull_backface";
    {
        gfx_cull = 1;
        static const float vnorm[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        static const float vrev[] = { -1,-1,0, -1,3,0, 3,-1,0 };
        int bits[2] = { 9, 9 };
        for (int part = 0; part < 2; part++) {
            Target tg;
            if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(51, "cull_backface"); return; }
            VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
            VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
            VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
            VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
            VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
            const float *verts = part == 0 ? vrev : vnorm;
            Buf vb;
            if (make_buf(36, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(51, "cull_backface"); return; }
            memcpy(vb.va, verts, 36); xunmap(vb.mem);
            float col[4] = { 1, 0, 0, 1 };
            VkCommandBuffer cmd = fresh_cmd();
            draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 3, 0, 0, 0, 1);
            submit_wait(cmd);
            uint32_t nb = 0;
            void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
            const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
            bits[part] = px[2] > 200 ? 1 : 0;
        }
        gfx_cull = 0;
        linelen = 0; lb_u32(bits[0]); lb_ch(','); lb_u32(bits[1]);
        emit_line(51, "cull_backface");
    }
    /* 52 line strip */
    cur_test = 52; CURNAME = "line_strip";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(52, "line_strip"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_LINE_STRIP, 3.0f, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,0,0, 1,0,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(52, "line_strip"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 2, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 32) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(40 * 64 + 32) * 4 + 2] > 200 ? 1 : 0);
        emit_line(52, "line_strip");
    }
    /* 53 triangle fan */
    cur_test = 53; CURNAME = "triangle_fan";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(53, "triangle_fan"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { 0,0,0, -1,-1,0, 1,-1,0, 1,1,0, -1,1,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(53, "triangle_fan"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 5, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(53, "triangle_fan");
    }
    /* 54 primitive restart */
    cur_test = 54; CURNAME = "prim_restart";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(54, "prim_restart"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_restart = 1;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        gfx_restart = 0;
        static const float verts[] = { -1,-1,0, 1,-1,0, 1,1,0, -1,1,0 };
        static const uint16_t idx[] = { 0, 1, 2, 0xFFFF, 1, 3, 2 };
        Buf vb, ib;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(sizeof idx, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, &ib) != 0) { lb("FAILMAKE"); emit_line(54, "prim_restart"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        memcpy(ib.va, idx, sizeof idx); xunmap(ib.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdBindIndexBuffer(cmd, ib.buf, 0, VK_INDEX_TYPE_UINT16);
        p_vkCmdDrawIndexed(cmd, 7, 1, 0, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (48 * 64 + 20) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(54, "prim_restart");
    }
    /* 55 atomic add */
    cur_test = 55; CURNAME = "atomic_add";
    {
        Buf b;
        if (make_buf(68, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(55, "atomic_add"); return; }
        memset(b.va, 0, 68); xunmap(b.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(ATOMIC_COMP, WORDS(ATOMIC_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)b.va;
        uint32_t sum = 0;
        for (int i = 0; i < 16; i++) sum += p[i];
        linelen = 0; lb_u32(p[16]); lb_ch(','); lb_u32(sum);
        emit_line(55, "atomic_add");
    }
    /* 56 workgroup shared reduction */
    cur_test = 56; CURNAME = "shared_reduce";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(56, "shared_reduce"); return; }
        memset(b.va, 0, 64); xunmap(b.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(SHARED_COMP, WORDS(SHARED_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)b.va;
        linelen = 0; lb_u32(p[0]); lb_ch(','); lb_u32(p[1]);
        emit_line(56, "shared_reduce");
    }
    /* 57 fragment-stage uniform buffer */
    cur_test = 57; CURNAME = "ubo_fragment";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(57, "ubo_fragment"); return; }
        Buf ub;
        if (make_buf(16, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, &ub) != 0) { lb("FAILMAKE"); emit_line(57, "ubo_fragment"); return; }
        float *up = (float *)ub.va;
        up[0] = 0; up[1] = 1; up[2] = 0; up[3] = 1;
        xunmap(ub.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { ub.buf, 0, 16 };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(UBOFRAG_FRAG, WORDS(UBOFRAG_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(57, "ubo_fragment"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(57, "ubo_fragment");
    }
    /* 58 separate texture + sampler descriptors */
    cur_test = 58; CURNAME = "separate_sampler";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(58, "separate_sampler"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(58, "separate_sampler"); return; }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding dbs[2] = {
            { 0, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL },
            { 1, VK_DESCRIPTOR_TYPE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL },
        };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 2, dbs };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz[2] = { { VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, 1 }, { VK_DESCRIPTOR_TYPE_SAMPLER, 1 } };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 2, psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo i0 = { VK_NULL_HANDLE, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkDescriptorImageInfo i1 = { sampler, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED };
        VkWriteDescriptorSet wrs[2] = {
            { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, &i0, NULL, NULL },
            { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 1, 0, 1, VK_DESCRIPTOR_TYPE_SAMPLER, &i1, NULL, NULL },
        };
        p_vkUpdateDescriptorSets(dev, 2, wrs, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(SEPSAMP_FRAG, WORDS(SEPSAMP_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(58, "separate_sampler"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(16 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(16 * 64 + 48) * 4 + 1] > 200 ? 1 : 0);
        emit_line(58, "separate_sampler");
    }
    /* 59 texel fetch */
    cur_test = 59; CURNAME = "texel_fetch";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(59, "texel_fetch"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(59, "texel_fetch"); return; }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(TEXFETCH_FRAG, WORDS(TEXFETCH_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(59, "texel_fetch"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        const unsigned char *pl = base + (32 * 64 + 16) * 4;
        const unsigned char *pr = base + (32 * 64 + 48) * 4;
        linelen = 0;
        lb_u32(pl[2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(pr[0] > 200 && pr[1] > 200 && pr[2] > 200 ? 1 : 0);
        emit_line(59, "texel_fetch");
    }
    /* 60 storage image load after store */
    cur_test = 60; CURNAME = "image_load";
    {
        VkImage img = make_img(4, 4, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!img) { lb("FAILMAKE"); emit_line(60, "image_load"); return; }
        VkImageView view = make_view(img, VK_FORMAT_R8G8B8A8_UNORM);
        /* store pass (imgstore.comp) */
        {
            VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
            VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
            VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
            CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
            VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1 };
            VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
            VkDescriptorPool dpool = VK_NULL_HANDLE;
            CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
            VkDescriptorSetLayout lays[] = { dsl };
            VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
            VkDescriptorSet dset = VK_NULL_HANDLE;
            CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
            VkDescriptorImageInfo ii = { VK_NULL_HANDLE, view, VK_IMAGE_LAYOUT_GENERAL };
            VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &ii, NULL, NULL };
            p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
            VkPipelineLayout layout = make_layout(&dsl, 0);
            VkShaderModule cs = make_shader(IMGSTORE_COMP, WORDS(IMGSTORE_COMP));
            VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
            VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
            VkPipeline pipe = VK_NULL_HANDLE;
            CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
            VkCommandBuffer cmd = fresh_cmd();
            p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
            p_vkCmdDispatch(cmd, 1, 1, 1);
            submit_wait(cmd);
        }
        /* load pass (imgload.comp) */
        Buf outb;
        if (make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &outb) != 0) { lb("FAILMAKE"); emit_line(60, "image_load"); return; }
        {
            VkDescriptorSetLayoutBinding dbs[2] = {
                { 0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
                { 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
            };
            VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 2, dbs };
            VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
            CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
            VkDescriptorPoolSize psz[2] = { { VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1 }, { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 } };
            VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 2, psz };
            VkDescriptorPool dpool = VK_NULL_HANDLE;
            CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
            VkDescriptorSetLayout lays[] = { dsl };
            VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
            VkDescriptorSet dset = VK_NULL_HANDLE;
            CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
            VkDescriptorImageInfo ii = { VK_NULL_HANDLE, view, VK_IMAGE_LAYOUT_GENERAL };
            VkDescriptorBufferInfo bi2 = { outb.buf, 0, VK_WHOLE_SIZE };
            VkWriteDescriptorSet wrs[2] = {
                { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &ii, NULL, NULL },
                { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 1, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL },
            };
            p_vkUpdateDescriptorSets(dev, 2, wrs, 0, NULL);
            VkPipelineLayout layout = make_layout(&dsl, 0);
            VkShaderModule cs = make_shader(IMGLOAD_COMP, WORDS(IMGLOAD_COMP));
            VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
            VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
            VkPipeline pipe = VK_NULL_HANDLE;
            CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
            VkCommandBuffer cmd = fresh_cmd();
            p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
            p_vkCmdDispatch(cmd, 1, 1, 1);
            submit_wait(cmd);
        }
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, outb.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)outb.va;
        linelen = 0; lb_u32(p[0]); lb_ch(','); lb_u32(p[1]);
        emit_line(60, "image_load");
    }
    /* 61 physical buffer dereference at offset */
    cur_test = 61; CURNAME = "phys_offset";
    {
        Buf b;
        if (make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(61, "phys_offset"); return; }
        float *p = (float *)b.va;
        p[0] = 41.0f; p[1] = 40.0f;
        VkBufferDeviceAddressInfo bai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, b.buf };
        uint64_t addr = p_vkGetBufferDeviceAddress(dev, &bai) + 4;
        VkShaderModule cs = make_shader(PHYS_COMP_SPIRV, WORDS(PHYS_COMP_SPIRV));
        VkPipelineLayout layout = make_layout(NULL, 8);
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 8, &addr);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        linelen = 0; lb_fixed3(p[0]); lb_ch(','); lb_fixed3(p[1]);
        emit_line(61, "phys_offset");
    }
    /* 62 cube texture +Z face */
    cur_test = 62; CURNAME = "cube_texture";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(62, "cube_texture"); return; }
        VkImage img = make_img_mip(2, 2, 1, 6, VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
        if (!img) { lb("FAILMAKE"); emit_line(62, "cube_texture"); return; }
        static const unsigned char faces[6][4] = {
            { 255,0,0,255 }, { 0,255,0,255 }, { 255,255,255,255 }, { 255,255,255,255 }, { 0,0,255,255 }, { 255,255,255,255 },
        };
        unsigned char cube_data[96];
        VkBufferImageCopy regions[6];
        for (uint32_t f = 0; f < 6; f++) {
            for (int t = 0; t < 4; t++) memcpy(cube_data + f * 16 + t * 4, faces[f], 4);
            regions[f] = (VkBufferImageCopy){ (uint64_t)f * 16, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, f, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        }
        if (stage_upload(img, cube_data, 96, regions, 6) != 0) { lb("FAILMAKE"); emit_line(62, "cube_texture"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, img, VK_IMAGE_VIEW_TYPE_CUBE, VK_FORMAT_R8G8B8A8_UNORM,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 6 } };
        VkImageView view = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &view));
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(CUBE_VERT, WORDS(CUBE_VERT));
        VkShaderModule fs = make_shader(CUBE_FRAG, WORDS(CUBE_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,1, 3,-1,1, -1,3,1 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(62, "cube_texture"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[0] > 200 ? 1 : 0);
        emit_line(62, "cube_texture");
    }
    /* 63 vertex pulling from SSBO */
    cur_test = 63; CURNAME = "vertex_pull";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(63, "vertex_pull"); return; }
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf sb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &sb) != 0) { lb("FAILMAKE"); emit_line(63, "vertex_pull"); return; }
        memcpy(sb.va, verts, sizeof verts); xunmap(sb.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { sb.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(VERTPULL_VERT, WORDS(VERTPULL_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, NULL, 0, NULL, 0);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(63, "vertex_pull");
    }
    /* 64 discard half */
    cur_test = 64; CURNAME = "discard_half";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(64, "discard_half"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(DISCARD_FRAG, WORDS(DISCARD_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(64, "discard_half"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(64, "discard_half");
    }
    /* 65 explicit mip LOD */
    cur_test = 65; CURNAME = "mip_lod";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(65, "mip_lod"); return; }
        VkImage tex = make_img_mip(4, 4, 2, 1, 0, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
        if (!tex) { lb("FAILMAKE"); emit_line(65, "mip_lod"); return; }
        unsigned char mip_data[80];
        for (int t = 0; t < 16; t++) { mip_data[t * 4] = 255; mip_data[t * 4 + 1] = 0; mip_data[t * 4 + 2] = 0; mip_data[t * 4 + 3] = 255; }
        for (int t = 0; t < 4; t++) { mip_data[64 + t * 4] = 0; mip_data[64 + t * 4 + 1] = 255; mip_data[64 + t * 4 + 2] = 0; mip_data[64 + t * 4 + 3] = 255; }
        VkBufferImageCopy regions[2] = {
            { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 4, 4, 1 } },
            { 64, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 1, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } },
        };
        if (stage_upload(tex, mip_data, 80, regions, 2) != 0) { lb("FAILMAKE"); emit_line(65, "mip_lod"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, tex, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_R8G8B8A8_UNORM,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_COLOR_BIT, 0, 2, 0, 1 } };
        VkImageView tview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &tview));
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, VK_LOD_CLAMP_NONE, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(MIPLOD_FRAG, WORDS(MIPLOD_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(65, "mip_lod"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(65, "mip_lod");
    }
    /* 66 border color sampling */
    cur_test = 66; CURNAME = "border_sample";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(66, "border_sample"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 0,255,0,255, 0,255,0,255, 0,255,0,255, 0,255,0,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(66, "border_sample"); return; }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_OPAQUE_WHITE, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEXUV_VERT, WORDS(TEXUV_VERT));
        VkShaderModule fs = make_shader(TEX_FRAG, WORDS(TEX_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 20, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32_SFLOAT, 12 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 2);
        static const float verts[] = { -1,-1,0, 0,0, 3,-1,0, 4,0, -1,3,0, 0,4 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(66, "border_sample"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        const unsigned char *pc = base + (16 * 64 + 16) * 4;
        const unsigned char *pb = base + (32 * 64 + 56) * 4;
        linelen = 0;
        lb_u32(pc[1] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(pb[0] > 200 && pb[1] > 200 && pb[2] > 200 ? 1 : 0);
        emit_line(66, "border_sample");
    }
    /* 67 timestamp ordering */
    cur_test = 67; CURNAME = "timestamp_order";
    {
        VkQueryPoolCreateInfo qci = { VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO, NULL, 0, VK_QUERY_TYPE_TIMESTAMP, 2 };
        VkQueryPool qp = VK_NULL_HANDLE;
        CHK(p_vkCreateQueryPool(dev, &qci, NULL, &qp));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdResetQueryPool(cmd, qp, 0, 2);
        p_vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, qp, 0);
        p_vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, qp, 1);
        submit_wait(cmd);
        uint64_t ts[2] = { 0, 0 };
        VkResult r = p_vkGetQueryPoolResults(dev, qp, 0, 2, 16, ts, 8, 0);
        linelen = 0;
        lb_u32(r == VK_SUCCESS && ts[1] > 0 && ts[1] >= ts[0] ? 1 : 0);
        emit_line(67, "timestamp_order");
    }
    /* 68 fence reuse after reset */
    cur_test = 68; CURNAME = "fence_reuse";
    {
        VkFenceCreateInfo fci = { VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, NULL, 0 };
        VkFence fn = VK_NULL_HANDLE;
        CHK(p_vkCreateFence(dev, &fci, NULL, &fn));
        int bits[5];
        bits[0] = p_vkGetFenceStatus(dev, fn) == VK_SUCCESS ? 1 : 0;
        VkCommandBuffer cmd = fresh_cmd();
        p_vkEndCommandBuffer(cmd);
        VkSubmitInfo si = { VK_STRUCTURE_TYPE_SUBMIT_INFO, NULL, 0, NULL, NULL, 1, &cmd, 0, NULL };
        CHK(p_vkQueueSubmit(queue, 1, &si, fn));
        bits[1] = p_vkWaitForFences(dev, 1, &fn, VK_TRUE, UINT64_MAX) == VK_SUCCESS ? 1 : 0;
        bits[2] = p_vkGetFenceStatus(dev, fn) == VK_SUCCESS ? 1 : 0;
        p_vkFreeCommandBuffers(dev, pool, 1, &cmd);
        CHK(p_vkResetFences(dev, 1, &fn));
        bits[3] = p_vkGetFenceStatus(dev, fn) == VK_SUCCESS ? 1 : 0;
        cmd = fresh_cmd();
        p_vkEndCommandBuffer(cmd);
        CHK(p_vkQueueSubmit(queue, 1, &si, fn));
        bits[4] = p_vkWaitForFences(dev, 1, &fn, VK_TRUE, UINT64_MAX) == VK_SUCCESS ? 1 : 0;
        p_vkFreeCommandBuffers(dev, pool, 1, &cmd);
        linelen = 0;
        for (int i = 0; i < 5; i++) { if (i) lb_ch(','); lb_u32(bits[i]); }
        emit_line(68, "fence_reuse");
    }
    /* 69 event reset via command buffer */
    cur_test = 69; CURNAME = "event_reset_cmd";
    {
        VkEventCreateInfo eci = { VK_STRUCTURE_TYPE_EVENT_CREATE_INFO, NULL, 0 };
        VkEvent ev = VK_NULL_HANDLE;
        CHK(p_vkCreateEvent(dev, &eci, NULL, &ev));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdSetEvent(cmd, ev, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT);
        submit_wait(cmd);
        int b1 = p_vkGetEventStatus(dev, ev) == VK_EVENT_SET ? 1 : 0;
        cmd = fresh_cmd();
        p_vkCmdResetEvent(cmd, ev, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT);
        submit_wait(cmd);
        int b2 = p_vkGetEventStatus(dev, ev) == VK_EVENT_SET ? 1 : 0;
        linelen = 0; lb_u32(b1); lb_ch(','); lb_u32(b2);
        emit_line(69, "event_reset_cmd");
    }
    /* 70 renderpass LOAD_OP_LOAD preserves contents */
    cur_test = 70; CURNAME = "rp_load_op";
    {
        VkImage img = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageView view = make_view(img, VK_FORMAT_B8G8R8A8_UNORM);
        if (!img || !view) { lb("FAILMAKE"); emit_line(70, "rp_load_op"); return; }
        VkAttachmentReference ref = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkSubpassDescription sub = { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 1, &ref, NULL, NULL, 0, NULL };
        VkAttachmentDescription att_clear = { 0, VK_FORMAT_B8G8R8A8_UNORM, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentDescription att_load = { 0, VK_FORMAT_B8G8R8A8_UNORM, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_LOAD, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkRenderPass rp_clear = VK_NULL_HANDLE, rp_load = VK_NULL_HANDLE;
        VkRenderPassCreateInfo rci1 = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, 1, &att_clear, 1, &sub, 0, NULL };
        VkRenderPassCreateInfo rci2 = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, 1, &att_load, 1, &sub, 0, NULL };
        CHK(p_vkCreateRenderPass(dev, &rci1, NULL, &rp_clear));
        CHK(p_vkCreateRenderPass(dev, &rci2, NULL, &rp_load));
        VkFramebuffer fb1 = VK_NULL_HANDLE, fb2 = VK_NULL_HANDLE;
        VkFramebufferCreateInfo fci1 = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp_clear, 1, &view, 64, 64, 1 };
        VkFramebufferCreateInfo fci2 = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp_load, 1, &view, 64, 64, 1 };
        CHK(p_vkCreateFramebuffer(dev, &fci1, NULL, &fb1));
        CHK(p_vkCreateFramebuffer(dev, &fci2, NULL, &fb2));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, rp_load, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 0,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(70, "rp_load_op"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 1, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi1 = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp_clear, fb1, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi1, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdEndRenderPass(cmd);
        VkRenderPassBeginInfo bi2 = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp_load, fb2, { { 0, 0 }, { 64, 64 } }, 0, NULL };
        p_vkCmdBeginRenderPass(cmd, &bi2, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 1] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(70, "rp_load_op");
    }
    /* 71 linear filtering at texel boundary */
    cur_test = 71; CURNAME = "texture_linear";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(71, "texture_linear"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(71, "texture_linear"); return; }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_LINEAR, VK_FILTER_LINEAR, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(TEX_FRAG, WORDS(TEX_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(71, "texture_linear"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (16 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] >= 100 && px[2] <= 160 ? 1 : 0); lb_ch(',');
        lb_u32(px[1] >= 100 && px[1] <= 160 ? 1 : 0);
        emit_line(71, "texture_linear");
    }
    /* 72/73 texture repeat + mirrored repeat (shared UV-scaled quad setup) */
    cur_test = 72; CURNAME = "texture_repeat";
    {
        for (int part = 0; part < 2; part++) {
            Target tg;
            if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(72 + part, part ? "texture_mirror" : "texture_repeat"); return; }
            VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
            static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
            VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
            if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(72 + part, part ? "texture_mirror" : "texture_repeat"); return; }
            VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
            VkSamplerAddressMode am = part ? VK_SAMPLER_ADDRESS_MODE_MIRRORED_REPEAT : VK_SAMPLER_ADDRESS_MODE_REPEAT;
            VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
                am, am, am, 0, VK_FALSE, 1, VK_FALSE, VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
            VkSampler sampler = VK_NULL_HANDLE;
            CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
            VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
            VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
            VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
            CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
            VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
            VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
            VkDescriptorPool dpool = VK_NULL_HANDLE;
            CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
            VkDescriptorSetLayout lays[] = { dsl };
            VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
            VkDescriptorSet dset = VK_NULL_HANDLE;
            CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
            VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
            VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
            p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
            VkPipelineLayout layout = make_layout(&dsl, 0);
            VkShaderModule vs = make_shader(TEXUV_VERT, WORDS(TEXUV_VERT));
            VkShaderModule fs = make_shader(TEX_FRAG, WORDS(TEX_FRAG));
            VkVertexInputBindingDescription binds[] = { { 0, 20, VK_VERTEX_INPUT_RATE_VERTEX } };
            VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32_SFLOAT, 12 } };
            VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 2);
            /* uv = 1.5*pos + 0.5 (visible range -1..2) */
            static const float verts[] = { -1,-1,0, -1,-1, 3,-1,0, 5,-1, -1,3,0, -1,5 };
            Buf vb;
            if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(72 + part, part ? "texture_mirror" : "texture_repeat"); return; }
            memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
            VkCommandBuffer cmd = fresh_cmd();
            VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
            VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
            p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
            p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
            p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
            VkDeviceSize off = 0;
            p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
            p_vkCmdDraw(cmd, 3, 1, 0, 0);
            p_vkCmdEndRenderPass(cmd);
            submit_wait(cmd);
            uint32_t nb = 0;
            void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
            const unsigned char *base = (const unsigned char *)va;
            if (part == 0) {
                const unsigned char *px = base + (16 * 64 + 56) * 4;
                linelen = 0;
                lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[0] > 200 ? 1 : 0);
                emit_line(72, "texture_repeat");
            } else {
                const unsigned char *px = base + (16 * 64 + 8) * 4;
                linelen = 0;
                lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
                emit_line(73, "texture_mirror");
            }
        }
    }
    /* 74 texture gather */
    cur_test = 74; CURNAME = "texture_gather";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(74, "texture_gather"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(74, "texture_gather"); return; }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(GATHER_FRAG, WORDS(GATHER_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(74, "texture_gather"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(16 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(48 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(74, "texture_gather");
    }
    /* 75 textureSize query */
    cur_test = 75; CURNAME = "texture_size";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(75, "texture_size"); return; }
        VkImage tex = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(75, "texture_size"); return; }
        VkImageView tview = make_view(tex, VK_FORMAT_R8G8B8A8_UNORM);
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, 0, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(TEXSIZE_FRAG, WORDS(TEXSIZE_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(75, "texture_size"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2]); emit_line(75, "texture_size");
    }
    /* 76 texel buffer fetch */
    cur_test = 76; CURNAME = "texel_buffer";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(76, "texel_buffer"); return; }
        Buf tb;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT, &tb) != 0) { lb("FAILMAKE"); emit_line(76, "texel_buffer"); return; }
        uint32_t *tp = (uint32_t *)tb.va;
        tp[0] = 255; tp[1] = 0; tp[2] = 0; tp[3] = 255;
        tp[4] = 0; tp[5] = 255; tp[6] = 0; tp[7] = 255;
        tp[8] = 0; tp[9] = 0; tp[10] = 255; tp[11] = 255;
        tp[12] = 255; tp[13] = 255; tp[14] = 255; tp[15] = 255;
        xunmap(tb.mem);
        VkBufferViewCreateInfo bvci = { VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO, NULL, 0, tb.buf, VK_FORMAT_R32G32B32A32_UINT, 0, 64 };
        VkBufferView bview = VK_NULL_HANDLE;
        CHK(p_vkCreateBufferView(dev, &bvci, NULL, &bview));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER, NULL, NULL, &bview };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(TEXELBUF_FRAG, WORDS(TEXELBUF_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(76, "texel_buffer"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(76, "texel_buffer");
    }
    /* 77 descriptor array of storage buffers */
    cur_test = 77; CURNAME = "descriptor_array";
    {
        Buf ba, bb;
        if (make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &ba) != 0 ||
            make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &bb) != 0) { lb("FAILMAKE"); emit_line(77, "descriptor_array"); return; }
        ((uint32_t *)ba.va)[0] = 41;
        memset(bb.va, 0, 16);
        xunmap(ba.mem); xunmap(bb.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 2, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 2 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo infos[2] = { { ba.buf, 0, VK_WHOLE_SIZE }, { bb.buf, 0, VK_WHOLE_SIZE } };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 2, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, infos, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(ARRAYBUF_COMP, WORDS(ARRAYBUF_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, bb.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        linelen = 0; lb_u32(((uint32_t *)bb.va)[0]);
        emit_line(77, "descriptor_array");
    }
    /* 78 depth bias (polygon offset) */
    cur_test = 78; CURNAME = "depth_bias";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, VK_FORMAT_D32_SFLOAT) != 0) { lb("FAILMAKE"); emit_line(78, "depth_bias"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pred = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 3, binds, 1, attrs, 1);
        gfx_bias_on = 1; gfx_bias_factor = -2.0f; gfx_bias_slope = 0.0f;
        VkPipeline pbias = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 3, binds, 1, attrs, 1);
        gfx_bias_on = 0; gfx_bias_factor = 0.0f;
        static const float verts[] = { -1,-1,0.5f, 3,-1,0.5f, -1,3,0.5f };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(78, "depth_bias"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 }, green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        clears[1].depthStencil.depth = 1.0f;
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkDeviceSize off = 0;
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pred);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pbias);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(78, "depth_bias");
    }
    /* 79 logic op XOR */
    cur_test = 79; CURNAME = "logic_op";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(79, "logic_op"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_logic_on = 1; gfx_logic_op = VK_LOGIC_OP_XOR;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        gfx_logic_on = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(79, "logic_op"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, green, 16, vb.buf, 3, 1, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(79, "logic_op");
    }
    /* 80 occlusion query counts passing samples */
    cur_test = 80; CURNAME = "occlusion_query";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, VK_FORMAT_D32_SFLOAT) != 0) { lb("FAILMAKE"); emit_line(80, "occlusion_query"); return; }
        VkQueryPoolCreateInfo qci = { VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO, NULL, 0, VK_QUERY_TYPE_OCCLUSION, 1 };
        VkQueryPool qp = VK_NULL_HANDLE;
        CHK(p_vkCreateQueryPool(dev, &qci, NULL, &qp));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 3, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0.5f, 3,-1,0.5f, -1,3,0.5f };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(80, "occlusion_query"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        clears[1].depthStencil.depth = 1.0f;
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBeginQuery(cmd, qp, 0, 0);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndQuery(cmd, qp, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint64_t res = 0;
        VkResult r = p_vkGetQueryPoolResults(dev, qp, 0, 1, 8, &res, 8, 0);
        linelen = 0;
        lb_u32(r == VK_SUCCESS ? (uint32_t)res : 0xFFFFFFFFu);
        emit_line(80, "occlusion_query");
    }
    /* 81 dynamic rendering LOAD preserves contents */
    cur_test = 81; CURNAME = "dyn_load";
    {
        VkImage img = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageView view = make_view(img, VK_FORMAT_B8G8R8A8_UNORM);
        if (!img || !view) { lb("FAILMAKE"); emit_line(81, "dyn_load"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 1, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkFormat fmt = VK_FORMAT_B8G8R8A8_UNORM;
        VkPipelineRenderingCreateInfoKHR pri = { VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO_KHR, NULL, 0, 1, &fmt, VK_FORMAT_UNDEFINED };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, &pri, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, NULL, &cb, NULL, push_layout, VK_NULL_HANDLE, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(81, "dyn_load"); return; }
        static const float verts[] = { -1,-1,0, 0,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(81, "dyn_load"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 1, 0, 0, 1 } } };
        VkRenderingAttachmentInfoKHR att1 = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, view, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, clear };
        VkRenderingInfoKHR ri1 = { VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att1, NULL, NULL };
        p_vkCmdBeginRendering(cmd, &ri1);
        p_vkCmdEndRendering(cmd);
        VkRenderingAttachmentInfoKHR att2 = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, view, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_LOAD, VK_ATTACHMENT_STORE_OP_STORE, clear };
        VkRenderingInfoKHR ri2 = { VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att2, NULL, NULL };
        p_vkCmdBeginRendering(cmd, &ri2);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 1] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(81, "dyn_load");
    }
    /* 82 dynamic rendering depth LOAD preserves depth */
    cur_test = 82; CURNAME = "dyn_depth_load";
    {
        VkImage img = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageView view = make_view(img, VK_FORMAT_B8G8R8A8_UNORM);
        VkImage dimg = make_img(64, 64, VK_FORMAT_D32_SFLOAT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageViewCreateInfo dvci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, dimg, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_D32_SFLOAT,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1 } };
        VkImageView dview = VK_NULL_HANDLE;
        if (!img || !view || !dimg) { lb("FAILMAKE"); emit_line(82, "dyn_depth_load"); return; }
        CHK(p_vkCreateImageView(dev, &dvci, NULL, &dview));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 1, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineDepthStencilStateCreateInfo dss = { VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, NULL, 0, VK_TRUE, VK_TRUE, VK_COMPARE_OP_LESS, VK_FALSE, 0, 0, 0, 0, 0, 0 };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkFormat fmt = VK_FORMAT_B8G8R8A8_UNORM;
        VkPipelineRenderingCreateInfoKHR pri = { VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO_KHR, NULL, 0, 1, &fmt, VK_FORMAT_D32_SFLOAT };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, &pri, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, &dss, &cb, NULL, push_layout, VK_NULL_HANDLE, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(82, "dyn_depth_load"); return; }
        static const float vfar[] = { -1,-1,0.5f, 3,-1,0.5f, -1,3,0.5f };
        static const float vnear[] = { -1,-1,0.75f, 3,-1,0.75f, -1,3,0.75f };
        Buf vbf, vbn;
        if (make_buf(sizeof vfar, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vbf) != 0 ||
            make_buf(sizeof vnear, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vbn) != 0) { lb("FAILMAKE"); emit_line(82, "dyn_depth_load"); return; }
        memcpy(vbf.va, vfar, sizeof vfar); xunmap(vbf.mem);
        memcpy(vbn.va, vnear, sizeof vnear); xunmap(vbn.mem);
        float red[4] = { 1, 0, 0, 1 }, green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkClearValue dclear = { .depthStencil = { 1.0f, 0 } };
        VkRenderingAttachmentInfoKHR att = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, view, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, clear };
        VkRenderingAttachmentInfoKHR datt1 = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, dview, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, dclear };
        VkRenderingInfoKHR ri1 = { VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att, &datt1, NULL };
        VkRenderingAttachmentInfoKHR datt2 = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, dview, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_LOAD, VK_ATTACHMENT_STORE_OP_STORE, dclear };
        VkRenderingAttachmentInfoKHR att2 = att;
        att2.loadOp = VK_ATTACHMENT_LOAD_OP_LOAD;
        VkRenderingInfoKHR ri2 = { VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att2, &datt2, NULL };
        VkDeviceSize off = 0;
        p_vkCmdBeginRendering(cmd, &ri1);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vbf.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        p_vkCmdBeginRendering(cmd, &ri2);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vbn.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(82, "dyn_depth_load");
    }
    /* 83 stencil increment-and-clamp, twice, then EQUAL */
    cur_test = 83; CURNAME = "stencil_increment";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, VK_FORMAT_D24_UNORM_S8_UINT) != 0) { lb("FAILMAKE"); emit_line(83, "stencil_increment"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_stencil_mode = 3; gfx_stencil_ref = 0;
        VkPipeline pinc = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 1, binds, 1, attrs, 1);
        gfx_stencil_mode = 2; gfx_stencil_ref = 2;
        VkPipeline pequal = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 1, binds, 1, attrs, 1);
        gfx_stencil_mode = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(83, "stencil_increment"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 }, green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        clears[1].depthStencil.depth = 1.0f;
        clears[1].depthStencil.stencil = 0;
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkDeviceSize off = 0;
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pinc);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pequal);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(83, "stencil_increment");
    }
    /* 84 trilinear mip blend at lod 0.5 */
    cur_test = 84; CURNAME = "trilinear";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(84, "trilinear"); return; }
        VkImage tex = make_img_mip(4, 4, 2, 1, 0, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
        if (!tex) { lb("FAILMAKE"); emit_line(84, "trilinear"); return; }
        unsigned char mip_data[80];
        for (int t = 0; t < 16; t++) { mip_data[t * 4] = 255; mip_data[t * 4 + 1] = 0; mip_data[t * 4 + 2] = 0; mip_data[t * 4 + 3] = 255; }
        for (int t = 0; t < 4; t++) { mip_data[64 + t * 4] = 0; mip_data[64 + t * 4 + 1] = 255; mip_data[64 + t * 4 + 2] = 0; mip_data[64 + t * 4 + 3] = 255; }
        VkBufferImageCopy regions[2] = {
            { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 4, 4, 1 } },
            { 64, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 1, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } },
        };
        if (stage_upload(tex, mip_data, 80, regions, 2) != 0) { lb("FAILMAKE"); emit_line(84, "trilinear"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, tex, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_R8G8B8A8_UNORM,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_COLOR_BIT, 0, 2, 0, 1 } };
        VkImageView tview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &tview));
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_LINEAR, VK_FILTER_LINEAR, VK_SAMPLER_MIPMAP_MODE_LINEAR,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, VK_LOD_CLAMP_NONE, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(TRILINEAR_FRAG, WORDS(TRILINEAR_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(84, "trilinear"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] >= 100 && px[2] <= 160 ? 1 : 0); lb_ch(',');
        lb_u32(px[1] >= 100 && px[1] <= 160 ? 1 : 0);
        emit_line(84, "trilinear");
    }
    /* 85 shadow-map compare sampling */
    cur_test = 85; CURNAME = "shadow_compare";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(85, "shadow_compare"); return; }
        VkImage tex = make_img_mip(2, 2, 1, 1, 0, VK_FORMAT_D32_SFLOAT, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
        if (!tex) { lb("FAILMAKE"); emit_line(85, "shadow_compare"); return; }
        static const float depths[4] = { 0.25f, 0.75f, 0.25f, 0.75f };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_DEPTH_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(tex, (const unsigned char *)depths, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(85, "shadow_compare"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, tex, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_D32_SFLOAT,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1 } };
        VkImageView tview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &tview));
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_TRUE,
            VK_COMPARE_OP_LESS_OR_EQUAL, 0, VK_LOD_CLAMP_NONE, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(SHADOW_FRAG, WORDS(SHADOW_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(85, "shadow_compare"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 2] > 200 ? 1 : 0);
        emit_line(85, "shadow_compare");
    }
    /* 86 multi-region buffer copy (swap halves) */
    cur_test = 86; CURNAME = "copy_regions";
    {
        Buf src, dst;
        if (make_buf(128, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &src) != 0 ||
            make_buf(64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &dst) != 0) { lb("FAILMAKE"); emit_line(86, "copy_regions"); return; }
        unsigned char *sp = (unsigned char *)src.va;
        for (int i = 0; i < 128; i++) sp[i] = (unsigned char)(i * 7 + 1);
        memset(dst.va, 0, 64);
        xunmap(src.mem); xunmap(dst.mem);
        VkBufferCopy regions[2] = { { 0, 32, 32 }, { 32, 0, 32 } };
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdCopyBuffer(cmd, src.buf, dst.buf, 2, regions);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, dst.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const unsigned char *dp = (const unsigned char *)dst.va;
        linelen = 0;
        lb_u32(dp[0]); lb_ch(','); lb_u32(dp[32]); lb_ch(','); lb_u32(dp[63]);
        emit_line(86, "copy_regions");
    }
    /* 87 partial fill buffer */
    cur_test = 87; CURNAME = "fill_partial";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(87, "fill_partial"); return; }
        unsigned char *p = (unsigned char *)b.va;
        for (int i = 0; i < 64; i++) p[i] = (unsigned char)(i * 7 + 1);
        xunmap(b.mem);
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdFillBuffer(cmd, b.buf, 16, 32, 0xA1B2C3D4u);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *w = (const uint32_t *)b.va;
        linelen = 0;
        lb_hex8(w[0]); lb_ch(','); lb_hex8(w[4]); lb_ch(','); lb_hex8(w[12]);
        emit_line(87, "fill_partial");
    }
    /* 88 copy image to image */
    cur_test = 88; CURNAME = "copy_image";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(88, "copy_image"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(88, "copy_image"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 3, 0, 0, 0, 1);
        submit_wait(cmd);
        VkImage dst = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!dst) { lb("FAILMAKE"); emit_line(88, "copy_image"); return; }
        cmd = fresh_cmd();
        VkImageCopy region = { { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 64, 64, 1 } };
        p_vkCmdCopyImage(cmd, tg.color, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, dst, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
        submit_wait(cmd);
        Target dt; memset(&dt, 0, sizeof dt); dt.w = 64; dt.h = 64; dt.color = dst;
        uint32_t nb = 0;
        void *va = copy_out(&dt, dst, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(88, "copy_image");
    }
    /* 89 clear color image */
    cur_test = 89; CURNAME = "clear_color_image";
    {
        VkImage img = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!img) { lb("FAILMAKE"); emit_line(89, "clear_color_image"); return; }
        VkClearColorValue green = { { 0, 1, 0, 1 } };
        VkImageSubresourceRange range = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        barrier_image(cmd, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        p_vkCmdClearColorImage(cmd, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &green, 1, &range);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[1] > 200 ? 1 : 0); emit_line(89, "clear_color_image");
    }
    /* 90 clear depth-stencil image */
    cur_test = 90; CURNAME = "clear_depth_image";
    {
        VkImage img = make_img_mip(64, 64, 1, 1, 0, VK_FORMAT_D32_SFLOAT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
        if (!img) { lb("FAILMAKE"); emit_line(90, "clear_depth_image"); return; }
        VkClearDepthStencilValue dv = { 0.25f, 7 };
        VkImageSubresourceRange range = { VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT, 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkImageMemoryBarrier b1 = { VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, NULL, 0, VK_ACCESS_TRANSFER_WRITE_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, img, range };
        p_vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &b1);
        p_vkCmdClearDepthStencilImage(cmd, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &dv, 1, &range);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &nb);
        float d = *(const float *)((const unsigned char *)va + (16 * 64 + 16) * 4);
        linelen = 0; lb_fixed3(d); emit_line(90, "clear_depth_image");
    }
    /* 91 blit image nearest upscale */
    cur_test = 91; CURNAME = "blit_image";
    {
        VkImage src = make_img(2, 2, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        static const unsigned char texels[16] = { 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,255 };
        VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } };
        if (stage_upload(src, texels, 16, &region, 1) != 0) { lb("FAILMAKE"); emit_line(91, "blit_image"); return; }
        VkImage dst = make_img(64, 64, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!dst) { lb("FAILMAKE"); emit_line(91, "blit_image"); return; }
        VkImageBlit blit = { { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { { 0, 0, 0 }, { 2, 2, 1 } }, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { { 0, 0, 0 }, { 64, 64, 1 } } };
        VkCommandBuffer cmd = fresh_cmd();
        barrier_image(cmd, dst, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        p_vkCmdBlitImage(cmd, src, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, dst, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &blit, VK_FILTER_NEAREST);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = dst;
        uint32_t nb = 0;
        void *va = copy_out(&tg, dst, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(16 * 64 + 16) * 4 + 0] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(48 * 64 + 48) * 4 + 0] > 200 ? 1 : 0);
        emit_line(91, "blit_image");
    }
    /* 92 resolve image (manual MSAA resolve) */
    cur_test = 92; CURNAME = "resolve_image";
    {
        VkImage msaa = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_4_BIT);
        VkImage single = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!msaa || !single) { lb("FAILMAKE"); emit_line(92, "resolve_image"); return; }
        VkImageView mview = make_view(msaa, VK_FORMAT_B8G8R8A8_UNORM);
        VkAttachmentDescription att = { 0, VK_FORMAT_B8G8R8A8_UNORM, VK_SAMPLE_COUNT_4_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentReference ref = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkSubpassDescription sub = { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 1, &ref, NULL, NULL, 0, NULL };
        VkRenderPassCreateInfo rpci = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, 1, &att, 1, &sub, 0, NULL };
        VkRenderPass rp = VK_NULL_HANDLE;
        CHK(p_vkCreateRenderPass(dev, &rpci, NULL, &rp));
        VkFramebufferCreateInfo fci = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp, 1, &mview, 64, 64, 1 };
        VkFramebuffer fb = VK_NULL_HANDLE;
        CHK(p_vkCreateFramebuffer(dev, &fci, NULL, &fb));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 4, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(92, "resolve_image"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp, fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        VkImageResolve region = { { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 64, 64, 1 } };
        barrier_image(cmd, single, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
        p_vkCmdResolveImage(cmd, msaa, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, single, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = single;
        uint32_t nb = 0;
        void *va = copy_out(&tg, single, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(92, "resolve_image");
    }
    /* 93 conditional rendering gates a draw */
    cur_test = 93; CURNAME = "conditional_rendering";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(93, "conditional_rendering"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb, cb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(4, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT | VK_BUFFER_USAGE_CONDITIONAL_RENDERING_BIT_EXT, &cb) != 0) { lb("FAILMAKE"); emit_line(93, "conditional_rendering"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float green[4] = { 0, 1, 0, 1 };
        int bits[2] = { 9, 9 };
        for (int round = 0; round < 2; round++) {
            *(uint32_t *)cb.va = round ? 1u : 0u;
            VkConditionalRenderingBeginInfoEXT cbi = { VK_STRUCTURE_TYPE_CONDITIONAL_RENDERING_BEGIN_INFO_EXT, NULL, cb.buf, 0 };
            VkCommandBuffer cmd = fresh_cmd();
            VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
            VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
            p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
            p_vkCmdBeginConditionalRenderingEXT(cmd, &cbi);
            p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
            p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
            VkDeviceSize off = 0;
            p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
            p_vkCmdDraw(cmd, 3, 1, 0, 0);
            p_vkCmdEndConditionalRenderingEXT(cmd);
            p_vkCmdEndRenderPass(cmd);
            submit_wait(cmd);
            uint32_t nb = 0;
            void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
            const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
            bits[round] = px[1] > 200 ? 1 : 0;
        }
        linelen = 0; lb_u32(bits[0]); lb_ch(','); lb_u32(bits[1]);
        emit_line(93, "conditional_rendering");
    }
    /* 94 memory aliasing: two buffers bound into overlapping regions of one allocation */
    cur_test = 94; CURNAME = "memory_aliasing";
    {
        uint32_t ti = find_mem_type(0xFFFFFFFFu, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
        VkMemoryAllocateInfo ai = { VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, NULL, 64, ti };
        VkDeviceMemory mem = VK_NULL_HANDLE;
        CHK(p_vkAllocateMemory(dev, &ai, NULL, &mem));
        VkBufferCreateInfo bci = { VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, NULL, 0, 32, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_SHARING_MODE_EXCLUSIVE, 0, NULL };
        VkBuffer ba = VK_NULL_HANDLE, bb = VK_NULL_HANDLE;
        CHK(p_vkCreateBuffer(dev, &bci, NULL, &ba));
        CHK(p_vkCreateBuffer(dev, &bci, NULL, &bb));
        CHK(p_vkBindBufferMemory(dev, ba, mem, 0));
        CHK(p_vkBindBufferMemory(dev, bb, mem, 32));
        void *va = NULL;
        CHK(p_vkMapMemory(dev, mem, 0, 64, 0, &va));
        unsigned char *mp = (unsigned char *)va;
        mp[32] = 10; mp[33] = 20; mp[34] = 30; mp[35] = 40;
        p_vkUnmapMemory(dev, mem);
        Buf rb;
        if (make_buf(4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &rb) != 0) { lb("FAILMAKE"); emit_line(94, "memory_aliasing"); return; }
        VkBufferCopy region = { 0, 0, 4 };
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdCopyBuffer(cmd, bb, rb.buf, 1, &region);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, rb.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const unsigned char *rp = (const unsigned char *)rb.va;
        uint32_t sum = rp[0] + rp[1] + rp[2] + rp[3];
        linelen = 0; lb_u32(sum);
        emit_line(94, "memory_aliasing");
    }
    /* 95 binary semaphore chain via QueueSubmit2 */
    cur_test = 95; CURNAME = "binary_sem_chain";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(95, "binary_sem_chain"); return; }
        memset(b.va, 0, 64); xunmap(b.mem);
        VkSemaphoreCreateInfo bsci = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, NULL, 0 };
        VkSemaphore bsem = VK_NULL_HANDLE;
        CHK(p_vkCreateSemaphore(dev, &bsci, NULL, &bsem));
        VkSemaphoreTypeCreateInfo tci = { VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, NULL, VK_SEMAPHORE_TYPE_TIMELINE, 0 };
        VkSemaphoreCreateInfo tsci = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, &tci, 0 };
        VkSemaphore tsem = VK_NULL_HANDLE;
        CHK(p_vkCreateSemaphore(dev, &tsci, NULL, &tsem));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(INCR_COMP, WORDS(INCR_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmds2[2];
        for (int step = 0; step < 2; step++) {
            VkCommandBuffer cmd = fresh_cmd();
            cmds2[step] = cmd;
            p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
            p_vkCmdDispatch(cmd, 1, 1, 1);
            CHK(p_vkEndCommandBuffer(cmd));
            VkCommandBufferSubmitInfo cbi = { VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO, NULL, cmd, 0 };
            VkSemaphoreSubmitInfo sig_extra;
            VkSubmitInfo2 si2;
            memset(&si2, 0, sizeof si2);
            si2.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2;
            si2.commandBufferInfoCount = 1;
            si2.pCommandBufferInfos = &cbi;
            if (step == 0) {
                VkSemaphoreSubmitInfo sig = { VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, NULL, bsem, 0, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT };
                sig_extra = sig;
                si2.signalSemaphoreInfoCount = 1;
                si2.pSignalSemaphoreInfos = &sig_extra;
            } else {
                VkSemaphoreSubmitInfo wth = { VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, NULL, bsem, 0, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT };
                VkSemaphoreSubmitInfo sig = { VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO, NULL, tsem, 7, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT };
                static VkSemaphoreSubmitInfo wth2, sig2;
                wth2 = wth; sig2 = sig;
                si2.waitSemaphoreInfoCount = 1;
                si2.pWaitSemaphoreInfos = &wth2;
                si2.signalSemaphoreInfoCount = 1;
                si2.pSignalSemaphoreInfos = &sig2;
            }
            CHK(p_vkQueueSubmit2(queue, 1, &si2, VK_NULL_HANDLE));
        }
        p_vkQueueWaitIdle(queue);
        p_vkFreeCommandBuffers(dev, pool, 2, cmds2);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        uint64_t tv = 0;
        p_vkGetSemaphoreCounterValue(dev, tsem, &tv);
        const uint32_t *p = (const uint32_t *)b.va;
        linelen = 0; lb_u32(p[0]); lb_ch(','); lb_u32((uint32_t)tv);
        emit_line(95, "binary_sem_chain");
    }
    /* 96 mip-level view samples/textures at its base level */
    cur_test = 96; CURNAME = "mip_view_level";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(96, "mip_view_level"); return; }
        VkImage tex = make_img_mip(4, 4, 2, 1, 0, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
        if (!tex) { lb("FAILMAKE"); emit_line(96, "mip_view_level"); return; }
        unsigned char mip_data[80];
        for (int t = 0; t < 16; t++) { mip_data[t * 4] = 255; mip_data[t * 4 + 1] = 0; mip_data[t * 4 + 2] = 0; mip_data[t * 4 + 3] = 255; }
        for (int t = 0; t < 4; t++) { mip_data[64 + t * 4] = 0; mip_data[64 + t * 4 + 1] = 255; mip_data[64 + t * 4 + 2] = 0; mip_data[64 + t * 4 + 3] = 255; }
        VkBufferImageCopy regions[2] = {
            { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 4, 4, 1 } },
            { 64, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 1, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } },
        };
        if (stage_upload(tex, mip_data, 80, regions, 2) != 0) { lb("FAILMAKE"); emit_line(96, "mip_view_level"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, tex, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_R8G8B8A8_UNORM,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_COLOR_BIT, 1, 1, 0, 1 } };
        VkImageView tview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &tview));
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, VK_LOD_CLAMP_NONE, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(TEXSIZE_FRAG, WORDS(TEXSIZE_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(96, "mip_view_level"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2]); emit_line(96, "mip_view_level");
    }
    /* 97 push descriptor set */
    cur_test = 97; CURNAME = "push_descriptor";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(97, "push_descriptor"); return; }
        memset(b.va, 0, 64);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(COMP, WORDS(COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, VK_NULL_HANDLE, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdPushDescriptorSetKHR(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &wr);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const float *p = (const float *)b.va;
        uint32_t sum = 0;
        for (int i = 0; i < 16; i++) sum += (uint32_t)(p[i] + 0.5f);
        linelen = 0; lb_u32(sum);
        emit_line(97, "push_descriptor");
    }
    /* 98 input attachment (subpass load) */
    cur_test = 98; CURNAME = "input_attachment";
    {
        VkImage imgA = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImage imgB = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!imgA || !imgB) { lb("FAILMAKE"); emit_line(98, "input_attachment"); return; }
        VkImageView vA = make_view(imgA, VK_FORMAT_B8G8R8A8_UNORM);
        VkImageView vB = make_view(imgB, VK_FORMAT_B8G8R8A8_UNORM);
        VkAttachmentDescription atts[2];
        for (int a = 0; a < 2; a++)
            atts[a] = (VkAttachmentDescription){ 0, VK_FORMAT_B8G8R8A8_UNORM, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentReference cref0 = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentReference iref0 = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentReference cref1 = { 1, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkSubpassDescription subs[2] = {
            { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 1, &cref0, NULL, NULL, 0, NULL },
            { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 1, &iref0, 1, &cref1, NULL, NULL, 0, NULL },
        };
        VkSubpassDependency dep = { 0, 1, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, VK_DEPENDENCY_BY_REGION_BIT };
        VkRenderPassCreateInfo rpci = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, NULL, 0, 2, atts, 2, subs, 1, &dep };
        VkRenderPass rp = VK_NULL_HANDLE;
        CHK(p_vkCreateRenderPass(dev, &rpci, NULL, &rp));
        VkImageView views[2] = { vA, vB };
        VkFramebufferCreateInfo fci = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp, 2, views, 64, 64, 1 };
        VkFramebuffer fb = VK_NULL_HANDLE;
        CHK(p_vkCreateFramebuffer(dev, &fci, NULL, &fb));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs0 = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkShaderModule fs1 = make_shader(SUBPASSLOAD_FRAG, WORDS(SUBPASSLOAD_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe0 = make_gfx(vs, fs0, rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        VkDescriptorSetLayoutBinding idb = { 0, VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo idci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &idb };
        VkDescriptorSetLayout idsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &idci, NULL, &idsl));
        VkPipelineLayout layout1 = make_layout(&idsl, 0);
        gfx_subpass = 1;
        VkPipeline pipe1 = make_gfx(vs, fs1, rp, layout1, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        gfx_subpass = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(98, "input_attachment"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clears[2];
        memset(clears, 0, sizeof clears);
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp, fb, { { 0, 0 }, { 64, 64 } }, 2, clears };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        VkDeviceSize off = 0;
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe0);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdNextSubpass(cmd, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe1);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        Target ta; memset(&ta, 0, sizeof ta); ta.w = 64; ta.h = 64; ta.color = imgA;
        Target tb; memset(&tb, 0, sizeof tb); tb.w = 64; tb.h = 64; tb.color = imgB;
        uint32_t nb = 0;
        void *vaA = copy_out(&ta, imgA, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        void *vaB = copy_out(&tb, imgB, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *pA = (const unsigned char *)vaA + (32 * 64 + 32) * 4;
        const unsigned char *pB = (const unsigned char *)vaB + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(pA[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(pB[1] > 200 ? 1 : 0);
        emit_line(98, "input_attachment");
    }
    /* 99 dynamic rendering depth resolve */
    cur_test = 99; CURNAME = "dyn_depth_resolve";
    {
        VkImage cimg = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_4_BIT);
        VkImageView cview = make_view(cimg, VK_FORMAT_B8G8R8A8_UNORM);
        VkImage csingle = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageView csview = make_view(csingle, VK_FORMAT_B8G8R8A8_UNORM);
        VkImage dimg = make_img(64, 64, VK_FORMAT_D32_SFLOAT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_4_BIT);
        VkImage dsingle = make_img(64, 64, VK_FORMAT_D32_SFLOAT, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        if (!cimg || !csingle || !dimg || !dsingle) { lb("FAILMAKE"); emit_line(99, "dyn_depth_resolve"); return; }
        VkImageViewCreateInfo dvci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, dimg, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_D32_SFLOAT,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1 } };
        VkImageView dview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &dvci, NULL, &dview));
        VkImageViewCreateInfo dvci2 = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, dsingle, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_D32_SFLOAT,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1 } };
        VkImageView dsview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &dvci2, NULL, &dsview));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 1, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_4_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineDepthStencilStateCreateInfo dss = { VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, NULL, 0, VK_TRUE, VK_TRUE, VK_COMPARE_OP_LESS, VK_FALSE, 0, 0, 0, 0, 0, 0 };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkFormat fmt = VK_FORMAT_B8G8R8A8_UNORM;
        VkPipelineRenderingCreateInfoKHR pri = { VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO_KHR, NULL, 0, 1, &fmt, VK_FORMAT_D32_SFLOAT };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, &pri, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, &dss, &cb, NULL, push_layout, VK_NULL_HANDLE, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(99, "dyn_depth_resolve"); return; }
        static const float verts[] = { -1,-1,0.5f, 3,-1,0.5f, -1,3,0.5f };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(99, "dyn_depth_resolve"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkClearValue dclear = { .depthStencil = { 1.0f, 0 } };
        VkRenderingAttachmentInfoKHR att = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, cview, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_AVERAGE_BIT, csview, VK_IMAGE_LAYOUT_GENERAL, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, clear };
        VkRenderingAttachmentInfoKHR datt = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, dview, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_MIN_BIT, dsview, VK_IMAGE_LAYOUT_GENERAL, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, dclear };
        VkRenderingInfoKHR ri = { VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att, &datt, NULL };
        p_vkCmdBeginRendering(cmd, &ri);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        submit_wait(cmd);
        Target tc; memset(&tc, 0, sizeof tc); tc.w = 64; tc.h = 64; tc.color = csingle;
        Target td; memset(&td, 0, sizeof td); td.w = 64; td.h = 64; td.color = dsingle;
        uint32_t nb = 0;
        void *va = copy_out(&tc, csingle, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_GENERAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        void *vd = copy_out(&td, dsingle, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_GENERAL, &nb);
        float d = *(const float *)((const unsigned char *)vd + (32 * 64 + 32) * 4);
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_fixed3(d);
        emit_line(99, "dyn_depth_resolve");
    }
    /* 100 transform feedback capture */
    cur_test = 100; CURNAME = "transform_feedback";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(100, "transform_feedback"); return; }
        Buf cap;
        if (make_buf(36, VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_BUFFER_BIT_EXT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &cap) != 0) { lb("FAILMAKE"); emit_line(100, "transform_feedback"); return; }
        memset(cap.va, 0, 36); xunmap(cap.mem);
        VkShaderModule vs = make_shader(TF_VERT, WORDS(TF_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkVertexInputBindingDescription binds[] = { { 0, 24, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12 } };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 2, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_TRUE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkPipelineLayout layout = make_layout(NULL, 0);
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, NULL, &cb, NULL, layout, tg.rp, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe) != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(100, "transform_feedback"); return; }
        static const float verts[] = { -1,-1,0, 1,0,0, 3,-1,0, 0,1,0, -1,3,0, 0,0,1 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(100, "transform_feedback"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkDeviceSize tf_off = 0, tf_size = 36;
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindTransformFeedbackBuffersEXT(cmd, 0, 1, &cap.buf, &tf_off, &tf_size);
        p_vkCmdBeginTransformFeedbackEXT(cmd, 0, 0, NULL, NULL);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndTransformFeedbackEXT(cmd, 0, 0, NULL, NULL);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, cap.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const float *fp = (const float *)cap.va;
        float sum = 0;
        for (int i = 0; i < 9; i++) sum += fp[i];
        linelen = 0; lb_fixed3(sum);
        emit_line(100, "transform_feedback");
    }
    /* 101 dynamic rendering stencil preserve + equal */
    cur_test = 101; CURNAME = "dyn_stencil";
    {
        VkImage img = make_img(64, 64, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_SAMPLE_COUNT_1_BIT);
        VkImageView view = make_view(img, VK_FORMAT_B8G8R8A8_UNORM);
        VkImage dimg = make_img_mip(64, 64, 1, 1, 0, VK_FORMAT_D24_UNORM_S8_UINT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT);
        VkImageViewCreateInfo dvci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, dimg, VK_IMAGE_VIEW_TYPE_2D, VK_FORMAT_D24_UNORM_S8_UINT,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT, 0, 1, 0, 1 } };
        VkImageView dview = VK_NULL_HANDLE;
        if (!img || !view || !dimg) { lb("FAILMAKE"); emit_line(101, "dyn_stencil"); return; }
        CHK(p_vkCreateImageView(dev, &dvci, NULL, &dview));
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineShaderStageCreateInfo stages[2] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_VERTEX_BIT, vs, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, 1, binds, 1, attrs };
        VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineDepthStencilStateCreateInfo dss_r = { VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_COMPARE_OP_ALWAYS, VK_FALSE, VK_TRUE,
            { VK_STENCIL_OP_REPLACE, VK_STENCIL_OP_REPLACE, VK_STENCIL_OP_REPLACE, VK_COMPARE_OP_ALWAYS, 0xff, 0xff, 5 },
            { VK_STENCIL_OP_REPLACE, VK_STENCIL_OP_REPLACE, VK_STENCIL_OP_REPLACE, VK_COMPARE_OP_ALWAYS, 0xff, 0xff, 5 }, 0.0f, 0.0f };
        VkPipelineDepthStencilStateCreateInfo dss_e = { VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_COMPARE_OP_ALWAYS, VK_FALSE, VK_TRUE,
            { VK_STENCIL_OP_KEEP, VK_STENCIL_OP_KEEP, VK_STENCIL_OP_KEEP, VK_COMPARE_OP_EQUAL, 0xff, 0xff, 5 },
            { VK_STENCIL_OP_KEEP, VK_STENCIL_OP_KEEP, VK_STENCIL_OP_KEEP, VK_COMPARE_OP_EQUAL, 0xff, 0xff, 5 }, 0.0f, 0.0f };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkFormat fmt = VK_FORMAT_B8G8R8A8_UNORM;
        VkPipelineRenderingCreateInfoKHR pri = { VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO_KHR, NULL, 0, 1, &fmt, VK_FORMAT_D24_UNORM_S8_UINT };
        VkPipeline pipes[2] = { VK_NULL_HANDLE, VK_NULL_HANDLE };
        VkPipelineDepthStencilStateCreateInfo *dsss[2] = { &dss_r, &dss_e };
        for (int pi = 0; pi < 2; pi++) {
            VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, &pri, 0, 2, stages, &vi, &ia, NULL, &vps, &rz, &ms, dsss[pi], &cb, NULL, push_layout, VK_NULL_HANDLE, 0, VK_NULL_HANDLE, -1 };
            if (p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipes[pi]) != VK_SUCCESS || !pipes[pi]) { lb("FAILPIPE"); emit_line(101, "dyn_stencil"); return; }
        }
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(101, "dyn_stencil"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float red[4] = { 1, 0, 0, 1 }, green[4] = { 0, 1, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkClearValue dclear = { .depthStencil = { 1.0f, 0 } };
        VkRenderingAttachmentInfoKHR att = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, view, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, clear };
        VkRenderingAttachmentInfoKHR datt = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, dview, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, dclear };
        VkRenderingAttachmentInfoKHR satt = { VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO_KHR, NULL, dview, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, VK_RESOLVE_MODE_NONE_KHR, VK_NULL_HANDLE, VK_IMAGE_LAYOUT_UNDEFINED, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, dclear };
        VkDeviceSize off = 0;
        p_vkCmdBeginRendering(cmd, &(VkRenderingInfoKHR){ VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att, &datt, &satt });
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipes[0]);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, red);
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        att.loadOp = VK_ATTACHMENT_LOAD_OP_LOAD;
        datt.loadOp = VK_ATTACHMENT_LOAD_OP_LOAD;
        satt.loadOp = VK_ATTACHMENT_LOAD_OP_LOAD;
        p_vkCmdBeginRendering(cmd, &(VkRenderingInfoKHR){ VK_STRUCTURE_TYPE_RENDERING_INFO_KHR, NULL, 0, { { 0, 0 }, { 64, 64 } }, 1, 0, 1, &att, &datt, &satt });
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipes[1]);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, green);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRendering(cmd);
        submit_wait(cmd);
        Target tg; memset(&tg, 0, sizeof tg); tg.w = 64; tg.h = 64; tg.color = img;
        uint32_t nb = 0;
        void *va = copy_out(&tg, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(101, "dyn_stencil");
    }
    /* 102 per-instance vertex attribute (divisor) */
    cur_test = 102; CURNAME = "instance_attribute";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(102, "instance_attribute"); return; }
        VkShaderModule vs = make_shader(INSTATTR_VERT, WORDS(INSTATTR_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX }, { 1, 12, VK_VERTEX_INPUT_RATE_INSTANCE } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 }, { 1, 1, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_divisor = 1;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 2, attrs, 2);
        gfx_divisor = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        static const float cols[] = { 1,0,0, 0,1,0 };
        Buf vb, ib;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(sizeof cols, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &ib) != 0) { lb("FAILMAKE"); emit_line(102, "instance_attribute"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        memcpy(ib.va, cols, sizeof cols); xunmap(ib.mem);
        float mvp[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 64, mvp);
        VkBuffer vbs[2] = { vb.buf, ib.buf };
        VkDeviceSize offs[2] = { 0, 0 };
        p_vkCmdBindVertexBuffers(cmd, 0, 2, vbs, offs);
        p_vkCmdDraw(cmd, 3, 2, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0;
        lb_u32(px[2] > 200 ? 1 : 0); lb_ch(','); lb_u32(px[1] > 200 ? 1 : 0);
        emit_line(102, "instance_attribute");
    }
    /* 103 dispatch indirect */
    cur_test = 103; CURNAME = "dispatch_indirect";
    {
        Buf b, ib;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0 ||
            make_buf(12, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &ib) != 0) { lb("FAILMAKE"); emit_line(103, "dispatch_indirect"); return; }
        memset(b.va, 0, 64); xunmap(b.mem);
        uint32_t *ip = (uint32_t *)ib.va;
        ip[0] = 1; ip[1] = 1; ip[2] = 1;
        xunmap(ib.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(INCR_COMP, WORDS(INCR_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatchIndirect(cmd, ib.buf, 0);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)b.va;
        linelen = 0; lb_u32(p[0]);
        emit_line(103, "dispatch_indirect");
    }
    /* 104 draw indexed indirect count */
    cur_test = 104; CURNAME = "indexed_indirect_count";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(104, "indexed_indirect_count"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        static const uint16_t idx[] = { 0, 1, 2 };
        Buf vb, ib, cb2, ixb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0 ||
            make_buf(20, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &ib) != 0 ||
            make_buf(6, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, &ixb) != 0 ||
            make_buf(4, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &cb2) != 0) { lb("FAILMAKE"); emit_line(104, "indexed_indirect_count"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        memcpy(ixb.va, idx, sizeof idx); xunmap(ixb.mem);
        uint32_t *ip = (uint32_t *)ib.va;
        ip[0] = 3; ip[1] = 1; ip[2] = 0; ip[3] = 0; ip[4] = 0;
        xunmap(ib.mem);
        *(uint32_t *)cb2.va = 1;
        xunmap(cb2.mem);
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, push_layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 16, col);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdBindIndexBuffer(cmd, ixb.buf, 0, VK_INDEX_TYPE_UINT16);
        p_vkCmdDrawIndexedIndirectCount(cmd, ib.buf, 0, cb2.buf, 0, 4, 20);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(104, "indexed_indirect_count");
    }
    /* 105 descriptor set free + realloc */
    cur_test = 105; CURNAME = "descriptor_free";
    {
        Buf b;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(105, "descriptor_free"); return; }
        memset(b.va, 0, 64); xunmap(b.mem);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, VK_DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET_BIT, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset1 = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset1));
        CHK(p_vkFreeDescriptorSets(dev, dpool, 1, &dset1));
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(INCR_COMP, WORDS(INCR_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)b.va;
        linelen = 0; lb_u32(p[0]);
        emit_line(105, "descriptor_free");
    }
    /* 106 2D array texture layer selection */
    cur_test = 106; CURNAME = "texture_2d_array";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(106, "texture_2d_array"); return; }
        VkImage tex = make_img_mip(2, 2, 1, 2, 0, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
        if (!tex) { lb("FAILMAKE"); emit_line(106, "texture_2d_array"); return; }
        unsigned char arr_data[32];
        for (int t = 0; t < 4; t++) { arr_data[t * 4] = 255; arr_data[t * 4 + 1] = 0; arr_data[t * 4 + 2] = 0; arr_data[t * 4 + 3] = 255; }
        for (int t = 0; t < 4; t++) { arr_data[16 + t * 4] = 0; arr_data[16 + t * 4 + 1] = 255; arr_data[16 + t * 4 + 2] = 0; arr_data[16 + t * 4 + 3] = 255; }
        VkBufferImageCopy regions[2] = {
            { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, { 0, 0, 0 }, { 2, 2, 1 } },
            { 16, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 1 }, { 0, 0, 0 }, { 2, 2, 1 } },
        };
        if (stage_upload(tex, arr_data, 32, regions, 2) != 0) { lb("FAILMAKE"); emit_line(106, "texture_2d_array"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, tex, VK_IMAGE_VIEW_TYPE_2D_ARRAY, VK_FORMAT_R8G8B8A8_UNORM,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 2 } };
        VkImageView tview = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &tview));
        VkSamplerCreateInfo sci2 = { VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, NULL, 0, VK_FILTER_NEAREST, VK_FILTER_NEAREST, VK_SAMPLER_MIPMAP_MODE_NEAREST,
            VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE, 0, VK_FALSE, 1, VK_FALSE,
            VK_COMPARE_OP_ALWAYS, 0, VK_LOD_CLAMP_NONE, VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK, VK_FALSE };
        VkSampler sampler = VK_NULL_HANDLE;
        CHK(p_vkCreateSampler(dev, &sci2, NULL, &sampler));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorImageInfo ii = { sampler, tview, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &ii, NULL, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule vs = make_shader(TEX_VERT, WORDS(TEX_VERT));
        VkShaderModule fs = make_shader(ARRAYTEX_FRAG, WORDS(ARRAYTEX_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(106, "texture_2d_array"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &dset, 0, NULL);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *base = (const unsigned char *)va;
        linelen = 0;
        lb_u32(base[(32 * 64 + 16) * 4 + 2] > 200 ? 1 : 0); lb_ch(',');
        lb_u32(base[(32 * 64 + 48) * 4 + 1] > 200 ? 1 : 0);
        emit_line(106, "texture_2d_array");
    }
    /* 107 storage texel buffer store */
    cur_test = 107; CURNAME = "texel_buffer_store";
    {
        Buf tb;
        if (make_buf(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &tb) != 0) { lb("FAILMAKE"); emit_line(107, "texel_buffer_store"); return; }
        memset(tb.va, 0, 64); xunmap(tb.mem);
        VkBufferViewCreateInfo bvci = { VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO, NULL, 0, tb.buf, VK_FORMAT_R32G32B32A32_UINT, 0, 64 };
        VkBufferView bview = VK_NULL_HANDLE;
        CHK(p_vkCreateBufferView(dev, &bvci, NULL, &bview));
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER, NULL, NULL, &bview };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(TEXELSTORE_COMP, WORDS(TEXELSTORE_COMP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, tb.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        const uint32_t *p = (const uint32_t *)tb.va;
        linelen = 0; lb_u32(p[4]); lb_ch(','); lb_u32(p[5]);
        emit_line(107, "texel_buffer_store");
    }
    /* 108 alpha-to-coverage MSAA */
    cur_test = 108; CURNAME = "alpha_to_coverage";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 4, 0) != 0) { lb("FAILMAKE"); emit_line(108, "alpha_to_coverage"); return; }
        VkShaderModule vs = make_shader(MS_VERT, WORDS(MS_VERT));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        gfx_a2c = 1;
        VkPipeline pipe = make_gfx(vs, fs, tg.rp, push_layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 4, 0, binds, 1, attrs, 1);
        gfx_a2c = 0;
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(108, "alpha_to_coverage"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        float col[4] = { 1, 0, 0, 0.5f };
        VkCommandBuffer cmd = fresh_cmd();
        draw_fullscreen(cmd, &tg, pipe, push_layout, col, 16, vb.buf, 3, 0, 0, 0, 1);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.resolve, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2]); emit_line(108, "alpha_to_coverage");
    }
    /* 109 trace rays pipeline (bonus if oracle differs) */
    cur_test = 109; CURNAME = "trace_rays";
    {
        Buf vbuf;
        if (make_buf(36, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &vbuf) != 0) { lb("FAILMAKE"); emit_line(109, "trace_rays"); return; }
        static const float tri[] = { -1,-1,0, 1,-1,0, 0,1,0 };
        memcpy(vbuf.va, tri, sizeof tri);
        xunmap(vbuf.mem);
        VkBufferDeviceAddressInfo bai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, vbuf.buf };
        VkDeviceAddress vaddr = p_vkGetBufferDeviceAddress(dev, &bai);
        VkAccelerationStructureGeometryTrianglesDataKHR tris;
        memset(&tris, 0, sizeof tris);
        tris.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR;
        tris.vertexFormat = VK_FORMAT_R32G32B32_SFLOAT;
        tris.vertexData.deviceAddress = vaddr;
        tris.vertexStride = 12;
        tris.maxVertex = 2;
        tris.indexType = VK_INDEX_TYPE_NONE_KHR;
        VkAccelerationStructureGeometryKHR geom;
        memset(&geom, 0, sizeof geom);
        geom.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR;
        geom.geometryType = VK_GEOMETRY_TYPE_TRIANGLES_KHR;
        geom.geometry.triangles = tris;
        geom.flags = VK_GEOMETRY_OPAQUE_BIT_KHR;
        VkAccelerationStructureBuildRangeInfoKHR range = { 1, 0, 0, 0 };
        const VkAccelerationStructureBuildRangeInfoKHR *ranges[] = { &range };
        VkAccelerationStructureBuildGeometryInfoKHR bgi = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR, NULL, VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR, 0, VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR, VK_NULL_HANDLE, VK_NULL_HANDLE, 1, &geom, NULL, { 0 } };
        VkAccelerationStructureBuildSizesInfoKHR sizes = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR, NULL, 0, 0, 0 };
        uint32_t counts[1] = { 1 };
        if (p_vkGetAccelerationStructureBuildSizesKHR)
            p_vkGetAccelerationStructureBuildSizesKHR(dev, VK_ACCELERATION_STRUCTURE_BUILD_TYPE_HOST_KHR, &bgi, counts, &sizes);
        uint64_t as_size = sizes.accelerationStructureSize ? sizes.accelerationStructureSize : 8192;
        uint64_t scratch_size = sizes.buildScratchSize > 65536 ? sizes.buildScratchSize : 65536;
        Buf scratch, dstbuf, ibuf;
        if (make_buf(scratch_size, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &scratch) != 0 ||
            make_buf(as_size > 8192 ? as_size : 8192, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &dstbuf) != 0 ||
            make_buf(64, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &ibuf) != 0) { lb("FAILMAKE"); emit_line(109, "trace_rays"); return; }
        VkAccelerationStructureCreateInfoKHR cci = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR, NULL, 0, dstbuf.buf, 0, as_size, VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR, 0 };
        VkAccelerationStructureKHR blas = VK_NULL_HANDLE;
        CHK(p_vkCreateAccelerationStructureKHR(dev, &cci, NULL, &blas));
        VkBufferDeviceAddressInfo sai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, scratch.buf };
        bgi.dstAccelerationStructure = blas;
        bgi.scratchData.deviceAddress = p_vkGetBufferDeviceAddress(dev, &sai);
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBuildAccelerationStructuresKHR(cmd, 1, &bgi, ranges);
        submit_wait(cmd);
        VkAccelerationStructureDeviceAddressInfoKHR dai = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR, NULL, blas };
        uint64_t blas_addr = p_vkGetAccelerationStructureDeviceAddressKHR(dev, &dai);
        float *ip = (float *)ibuf.va;
        for (int i = 0; i < 12; i++) ip[i] = 0;
        ip[0] = ip[5] = ip[10] = 1.0f;
        uint32_t *packed = (uint32_t *)(ip + 12);
        packed[0] = 42u | (0xffu << 24);
        packed[1] = 0;
        memcpy(packed + 2, &blas_addr, 8);
        xunmap(ibuf.mem);
        VkAccelerationStructureGeometryInstancesDataKHR inst_data;
        memset(&inst_data, 0, sizeof inst_data);
        inst_data.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_INSTANCES_DATA_KHR;
        VkBufferDeviceAddressInfo iai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, ibuf.buf };
        inst_data.data.deviceAddress = p_vkGetBufferDeviceAddress(dev, &iai);
        VkAccelerationStructureGeometryKHR tgeom;
        memset(&tgeom, 0, sizeof tgeom);
        tgeom.sType = VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR;
        tgeom.geometryType = VK_GEOMETRY_TYPE_INSTANCES_KHR;
        tgeom.geometry.instances = inst_data;
        VkAccelerationStructureBuildGeometryInfoKHR tbgi = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR, NULL, VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR, 0, VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR, VK_NULL_HANDLE, VK_NULL_HANDLE, 1, &tgeom, NULL, { 0 } };
        VkAccelerationStructureBuildSizesInfoKHR tsizes = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR, NULL, 0, 0, 0 };
        if (p_vkGetAccelerationStructureBuildSizesKHR)
            p_vkGetAccelerationStructureBuildSizesKHR(dev, VK_ACCELERATION_STRUCTURE_BUILD_TYPE_HOST_KHR, &tbgi, counts, &tsizes);
        uint64_t tas_size = tsizes.accelerationStructureSize ? tsizes.accelerationStructureSize : 8192;
        uint64_t tscratch_size = tsizes.buildScratchSize > scratch_size ? tsizes.buildScratchSize : scratch_size;
        Buf tdst, tscratch;
        if (make_buf(tscratch_size, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &tscratch) != 0 ||
            make_buf(tas_size > 8192 ? tas_size : 8192, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT, &tdst) != 0) { lb("FAILMAKE"); emit_line(109, "trace_rays"); return; }
        VkAccelerationStructureCreateInfoKHR tcci = { VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR, NULL, 0, tdst.buf, 0, tas_size, VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR, 0 };
        VkAccelerationStructureKHR tlas = VK_NULL_HANDLE;
        CHK(p_vkCreateAccelerationStructureKHR(dev, &tcci, NULL, &tlas));
        VkBufferDeviceAddressInfo tsai = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, tscratch.buf };
        tbgi.dstAccelerationStructure = tlas;
        tbgi.scratchData.deviceAddress = p_vkGetBufferDeviceAddress(dev, &tsai);
        cmd = fresh_cmd();
        p_vkCmdBuildAccelerationStructuresKHR(cmd, 1, &tbgi, ranges);
        submit_wait(cmd);
        Buf vals;
        if (make_buf(16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &vals) != 0) { lb("FAILMAKE"); emit_line(109, "trace_rays"); return; }
        memset(vals.va, 0, 16); xunmap(vals.mem);
        VkDescriptorSetLayoutBinding dbs[2] = {
            { 0, VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR, 1, VK_SHADER_STAGE_RAYGEN_BIT_KHR, NULL },
            { 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_RAYGEN_BIT_KHR, NULL },
        };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 2, dbs };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz[2] = { { VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR, 1 }, { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 } };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 2, psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai2, &dset));
        VkWriteDescriptorSetAccelerationStructureKHR aw = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET_ACCELERATION_STRUCTURE_KHR, NULL, 1, &tlas };
        VkWriteDescriptorSet wr0 = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, &aw, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR, NULL, NULL, NULL };
        VkDescriptorBufferInfo bi2 = { vals.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr1 = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 1, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        VkWriteDescriptorSet wrs[2] = { wr0, wr1 };
        p_vkUpdateDescriptorSets(dev, 2, wrs, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 32);
        VkShaderModule rgen = make_shader(RT_RGEN, WORDS(RT_RGEN));
        VkShaderModule rmiss = make_shader(RT_RMISS, WORDS(RT_RMISS));
        VkShaderModule rchit = make_shader(RT_RCHIT, WORDS(RT_RCHIT));
        VkPipelineShaderStageCreateInfo stages[3] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_RAYGEN_BIT_KHR, rgen, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_MISS_BIT_KHR, rmiss, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_CLOSEST_HIT_BIT_KHR, rchit, "main", NULL },
        };
        VkRayTracingShaderGroupCreateInfoKHR groups[3] = {
            { VK_STRUCTURE_TYPE_RAY_TRACING_SHADER_GROUP_CREATE_INFO_KHR, NULL, VK_RAY_TRACING_SHADER_GROUP_TYPE_GENERAL_KHR, 0, VK_SHADER_UNUSED_KHR, VK_SHADER_UNUSED_KHR, VK_SHADER_UNUSED_KHR },
            { VK_STRUCTURE_TYPE_RAY_TRACING_SHADER_GROUP_CREATE_INFO_KHR, NULL, VK_RAY_TRACING_SHADER_GROUP_TYPE_GENERAL_KHR, 1, VK_SHADER_UNUSED_KHR, VK_SHADER_UNUSED_KHR, VK_SHADER_UNUSED_KHR },
            { VK_STRUCTURE_TYPE_RAY_TRACING_SHADER_GROUP_CREATE_INFO_KHR, NULL, VK_RAY_TRACING_SHADER_GROUP_TYPE_TRIANGLES_HIT_GROUP_KHR, VK_SHADER_UNUSED_KHR, 2, VK_SHADER_UNUSED_KHR, VK_SHADER_UNUSED_KHR },
        };
        VkRayTracingPipelineCreateInfoKHR rpci = { VK_STRUCTURE_TYPE_RAY_TRACING_PIPELINE_CREATE_INFO_KHR, NULL, 0, 3, stages, 3, groups, 1, NULL, NULL, NULL, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        {
            VkResult rr = p_vkCreateRayTracingPipelinesKHR(dev, VK_NULL_HANDLE, VK_NULL_HANDLE, 1, &rpci, NULL, &pipe);
            if (rr != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(109, "trace_rays"); return; }
        }
        Buf handles;
        if (make_buf(96, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &handles) != 0) { lb("FAILMAKE"); emit_line(109, "trace_rays"); return; }
        CHK(p_vkGetRayTracingShaderGroupHandlesKHR(dev, pipe, 0, 3, 96, handles.va));
        Buf sbt[3];
        VkStridedDeviceAddressRegionKHR sbt_regions[3];
        for (int i = 0; i < 3; i++) {
            if (make_buf(32, VK_BUFFER_USAGE_SHADER_BINDING_TABLE_BIT_KHR | VK_BUFFER_USAGE_TRANSFER_DST_BIT, &sbt[i]) != 0) { lb("FAILMAKE"); emit_line(109, "trace_rays"); return; }
            memcpy(sbt[i].va, (const unsigned char *)handles.va + i * 32, 32);
            xunmap(sbt[i].mem);
            VkBufferDeviceAddressInfo bai2 = { VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, NULL, sbt[i].buf };
            sbt_regions[i].deviceAddress = p_vkGetBufferDeviceAddress(dev, &bai2);
            sbt_regions[i].stride = 32;
            sbt_regions[i].size = 32;
        }
        VkStridedDeviceAddressRegionKHR zero_region = { 0, 0, 0 };
        float pushv[8] = { 0, 0, -5, 100, 0, 0, 1, 0 };
        cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_RAY_TRACING_KHR, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_RAY_TRACING_KHR, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_ALL_GRAPHICS, 0, 32, pushv);
        p_vkCmdTraceRaysKHR(cmd, &sbt_regions[0], &sbt_regions[1], &sbt_regions[2], &zero_region, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range2 = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, vals.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range2);
        const float *vp = (const float *)vals.va;
        linelen = 0; lb_fixed3(vp[0]); lb_ch(','); lb_fixed3(vp[1]);
        emit_line(109, "trace_rays");
    }
    /* 110 multiview renders both views to array layers */
    cur_test = 110; CURNAME = "multiview";
    {
        VkImage img = make_img_mip(64, 64, 1, 2, 0, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
        if (!img) { lb("FAILMAKE"); emit_line(110, "multiview"); return; }
        VkImageViewCreateInfo vci = { VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, NULL, 0, img, VK_IMAGE_VIEW_TYPE_2D_ARRAY, VK_FORMAT_B8G8R8A8_UNORM,
            { VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY },
            { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 2 } };
        VkImageView view = VK_NULL_HANDLE;
        CHK(p_vkCreateImageView(dev, &vci, NULL, &view));
        VkAttachmentDescription att = { 0, VK_FORMAT_B8G8R8A8_UNORM, VK_SAMPLE_COUNT_1_BIT, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, VK_ATTACHMENT_LOAD_OP_DONT_CARE, VK_ATTACHMENT_STORE_OP_DONT_CARE, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkAttachmentReference ref = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        VkSubpassDescription sub = { 0, VK_PIPELINE_BIND_POINT_GRAPHICS, 0, NULL, 1, &ref, NULL, NULL, 0, NULL };
        uint32_t view_mask = 0b11;
        VkRenderPassMultiviewCreateInfo mvci = { VK_STRUCTURE_TYPE_RENDER_PASS_MULTIVIEW_CREATE_INFO_KHR, NULL, 1, &view_mask, 0, NULL, 0, NULL };
        VkRenderPassCreateInfo rpci = { VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, &mvci, 0, 1, &att, 1, &sub, 0, NULL };
        VkRenderPass rp = VK_NULL_HANDLE;
        CHK(p_vkCreateRenderPass(dev, &rpci, NULL, &rp));
        VkFramebufferCreateInfo fci = { VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, NULL, 0, rp, 1, &view, 64, 64, 1 };
        VkFramebuffer fb = VK_NULL_HANDLE;
        CHK(p_vkCreateFramebuffer(dev, &fci, NULL, &fb));
        VkShaderModule vs = make_shader(MV_VERT, WORDS(MV_VERT));
        VkShaderModule fs = make_shader(TRI_FRAG, WORDS(TRI_FRAG));
        VkVertexInputBindingDescription binds[] = { { 0, 12, VK_VERTEX_INPUT_RATE_VERTEX } };
        VkVertexInputAttributeDescription attrs[] = { { 0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0 } };
        VkPipelineLayout layout = make_layout(NULL, 0);
        VkPipeline pipe = make_gfx(vs, fs, rp, layout, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, 1, 1, 0, binds, 1, attrs, 1);
        static const float verts[] = { -1,-1,0, 3,-1,0, -1,3,0 };
        Buf vb;
        if (make_buf(sizeof verts, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &vb) != 0) { lb("FAILMAKE"); emit_line(110, "multiview"); return; }
        memcpy(vb.va, verts, sizeof verts); xunmap(vb.mem);
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, rp, fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        VkDeviceSize off = 0;
        p_vkCmdBindVertexBuffers(cmd, 0, 1, &vb.buf, &off);
        p_vkCmdDraw(cmd, 3, 1, 0, 0);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        int bits[2] = { 9, 9 };
        for (int layer = 0; layer < 2; layer++) {
            Buf rb;
            if (make_buf(64 * 64 * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &rb) != 0) { lb("FAILMAKE"); emit_line(110, "multiview"); return; }
            VkCommandBuffer c2 = fresh_cmd();
            VkBufferImageCopy region = { 0, 0, 0, { VK_IMAGE_ASPECT_COLOR_BIT, 0, (uint32_t)layer, 1 }, { 0, 0, 0 }, { 64, 64, 1 } };
            barrier_image(c2, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
            p_vkCmdCopyImageToBuffer(c2, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, rb.buf, 1, &region);
            submit_wait(c2);
            VkMappedMemoryRange rr = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, rb.mem, 0, VK_WHOLE_SIZE };
            p_vkInvalidateMappedMemoryRanges(dev, 1, &rr);
            const unsigned char *px = (const unsigned char *)rb.va + (32 * 64 + 32) * 4;
            bits[layer] = layer == 0 ? (px[2] > 200 ? 1 : 0) : (px[1] > 200 ? 1 : 0);
        }
        linelen = 0; lb_u32(bits[0]); lb_ch(','); lb_u32(bits[1]);
        emit_line(110, "multiview");
    }
    /* 23 cooperative matrix */
    cur_test = 23; CURNAME = "coop";
    {
        Buf b;
        if (make_buf(192 * 4, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &b) != 0) { lb("FAILMAKE"); emit_line(23, "coop"); return; }
        float *p = (float *)b.va;
        for (int i = 0; i < 192; i++) p[i] = 0;
        for (int i = 0; i < 8; i++) p[i * 8 + i] = 1.0f;
        for (int i = 0; i < 64; i++) p[64 + i] = (float)(i + 1);
        VkDescriptorSetLayoutBinding db = { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
        VkDescriptorSetLayoutCreateInfo dci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, NULL, 0, 1, &db };
        VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorSetLayout(dev, &dci, NULL, &dsl));
        VkDescriptorPoolSize psz = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
        VkDescriptorPoolCreateInfo pci2 = { VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, NULL, 0, 1, 1, &psz };
        VkDescriptorPool dpool = VK_NULL_HANDLE;
        CHK(p_vkCreateDescriptorPool(dev, &pci2, NULL, &dpool));
        VkDescriptorSetLayout lays[] = { dsl };
        VkDescriptorSetAllocateInfo dai = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, NULL, dpool, 1, lays };
        VkDescriptorSet dset = VK_NULL_HANDLE;
        CHK(p_vkAllocateDescriptorSets(dev, &dai, &dset));
        VkDescriptorBufferInfo bi2 = { b.buf, 0, VK_WHOLE_SIZE };
        VkWriteDescriptorSet wr = { VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, NULL, dset, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, NULL, &bi2, NULL };
        p_vkUpdateDescriptorSets(dev, 1, &wr, 0, NULL);
        VkPipelineLayout layout = make_layout(&dsl, 0);
        VkShaderModule cs = make_shader(COOP, WORDS(COOP));
        VkPipelineShaderStageCreateInfo st = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_COMPUTE_BIT, cs, "main", NULL };
        VkComputePipelineCreateInfo cpi = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, NULL, 0, st, layout, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        CHK(p_vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &pipe));
        VkCommandBuffer cmd = fresh_cmd();
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
        p_vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &dset, 0, NULL);
        p_vkCmdDispatch(cmd, 1, 1, 1);
        submit_wait(cmd);
        VkMappedMemoryRange range = { VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, NULL, b.mem, 0, VK_WHOLE_SIZE };
        p_vkInvalidateMappedMemoryRanges(dev, 1, &range);
        uint32_t sum = 0;
        for (int i = 0; i < 64; i++) sum += (uint32_t)(p[128 + i] + 0.5f);
        linelen = 0; lb_u32(sum); emit_line(23, "coop");
    }    /* 24 mesh triangle */
    cur_test = 24; CURNAME = "mesh";
    {
        Target tg;
        if (make_target(&tg, 64, 64, VK_FORMAT_B8G8R8A8_UNORM, 1, 0) != 0) { lb("FAILMAKE"); emit_line(24, "mesh"); return; }
        VkShaderModule mesh = make_shader(MESHS, WORDS(MESHS));
        VkShaderModule task = make_shader(TASK, WORDS(TASK));
        VkShaderModule fs = make_shader(MS_FRAG, WORDS(MS_FRAG));
        VkPipelineShaderStageCreateInfo stages[3] = {
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_TASK_BIT_EXT, task, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_MESH_BIT_EXT, mesh, "main", NULL },
            { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, NULL, 0, VK_SHADER_STAGE_FRAGMENT_BIT, fs, "main", NULL },
        };
        VkViewport vp = { 0, 0, 64, 64, 0, 1 };
        VkRect2D sc = { { 0, 0 }, { 64, 64 } };
        VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
        VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE, VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, 1 };
        VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0, VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
        VkPipelineColorBlendAttachmentState ba = { VK_FALSE, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_ONE, VK_BLEND_FACTOR_ZERO, VK_BLEND_OP_ADD, 0xf };
        VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
        VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 3, stages, NULL, NULL, NULL, &vps, &rz, &ms, NULL, &cb, NULL, push_layout, tg.rp, 0, VK_NULL_HANDLE, -1 };
        VkPipeline pipe = VK_NULL_HANDLE;
        VkResult r = p_vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gi, NULL, &pipe);
        if (r != VK_SUCCESS || !pipe) { lb("FAILPIPE"); emit_line(24, "mesh"); return; }
        float col[4] = { 1, 0, 0, 1 };
        VkCommandBuffer cmd = fresh_cmd();
        VkClearValue clear = { .color = { { 0, 0, 0, 1 } } };
        VkRenderPassBeginInfo bi = { VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, NULL, tg.rp, tg.fb, { { 0, 0 }, { 64, 64 } }, 1, &clear };
        p_vkCmdBeginRenderPass(cmd, &bi, VK_SUBPASS_CONTENTS_INLINE);
        p_vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
        p_vkCmdPushConstants(cmd, tg.rp ? push_layout : push_layout, VK_SHADER_STAGE_FRAGMENT_BIT, 0, 16, col);
        p_vkCmdDrawMeshTasksEXT(cmd, 1, 1, 1);
        p_vkCmdEndRenderPass(cmd);
        submit_wait(cmd);
        uint32_t nb = 0;
        void *va = copy_out(&tg, tg.color, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, &nb);
        const unsigned char *px = (const unsigned char *)va + (32 * 64 + 32) * 4;
        linelen = 0; lb_u32(px[2] > 200 ? 1 : 0); emit_line(24, "mesh");
    }

}
