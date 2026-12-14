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
    VkPipelineVertexInputStateCreateInfo vi = { VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, NULL, 0, nbinds, binds, nattrs, attrs };
    VkPipelineInputAssemblyStateCreateInfo ia = { VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, NULL, 0, topology, VK_FALSE };
    VkViewport vp = { 0, 0, 64, 64, 0, 1 };
    VkRect2D sc = { { 0, 0 }, { 64, 64 } };
    VkPipelineViewportStateCreateInfo vps = { VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, NULL, 0, 1, &vp, 1, &sc };
    VkPipelineRasterizationStateCreateInfo rz = { VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_FALSE,
        VK_POLYGON_MODE_FILL, VK_CULL_MODE_NONE, VK_FRONT_FACE_COUNTER_CLOCKWISE, VK_FALSE, 0, 0, 0, line_width };
    VkPipelineMultisampleStateCreateInfo ms = { VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, NULL, 0,
        samples >= 4 ? VK_SAMPLE_COUNT_4_BIT : VK_SAMPLE_COUNT_1_BIT, VK_FALSE, 0, NULL, VK_FALSE, VK_FALSE };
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
        dss.front = gfx_stencil_mode == 1 ? ss : sk;
        dss.back = dss.front;
    } else {
        dss.stencilTestEnable = VK_FALSE;
    }
    VkPipelineColorBlendAttachmentState ba = { gfx_blend ? VK_TRUE : VK_FALSE, VK_BLEND_FACTOR_SRC_ALPHA, VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA, VK_BLEND_OP_ADD, VK_BLEND_FACTOR_SRC_ALPHA, VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA, VK_BLEND_OP_ADD, 0xf };
    if (!gfx_blend) { ba.srcColorBlendFactor = VK_BLEND_FACTOR_ONE; ba.dstColorBlendFactor = VK_BLEND_FACTOR_ZERO; ba.srcAlphaBlendFactor = VK_BLEND_FACTOR_ONE; ba.dstAlphaBlendFactor = VK_BLEND_FACTOR_ZERO; }
    static const VkDynamicState dyn_scissor[] = { VK_DYNAMIC_STATE_SCISSOR };
    static const VkDynamicState dyn_viewport_scissor[] = { VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR };
    VkPipelineColorBlendStateCreateInfo cb = { VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, NULL, 0, VK_FALSE, VK_LOGIC_OP_COPY, 1, &ba, { 0, 0, 0, 0 } };
    VkPipelineDynamicStateCreateInfo dyn = { VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO, NULL, 0,
        gfx_dyn_scissor ? 2u : 0u, gfx_dyn_scissor ? dyn_viewport_scissor : NULL };
    (void)dyn_scissor;
    VkGraphicsPipelineCreateInfo gi = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, NULL, 0, 2, stages, vs ? &vi : NULL, &ia, NULL, &vps, &rz, &ms,
        depthmode ? &dss : NULL, &cb, gfx_dyn_scissor ? &dyn : NULL, layout, rp, 0, VK_NULL_HANDLE, -1 };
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
        f2.pNext = &bda; bda.pNext = &rq; rq.pNext = &asf; asf.pNext = &rtp; rtp.pNext = &mf; mf.pNext = &cmf;
        /* query support first (zero the bools, read back) */
        VkPhysicalDeviceFeatures2 q2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, NULL, { 0 } };
        VkPhysicalDeviceBufferDeviceAddressFeatures qb = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceRayQueryFeaturesKHR qr = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceAccelerationStructureFeaturesKHR qa = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR, NULL, VK_FALSE };
        VkPhysicalDeviceRayTracingPipelineFeaturesKHR qp = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_PIPELINE_FEATURES_KHR, NULL, VK_FALSE, VK_FALSE, VK_FALSE, VK_FALSE, VK_FALSE };
        VkPhysicalDeviceMeshShaderFeaturesEXT qm = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT, NULL, VK_FALSE, VK_FALSE };
        VkPhysicalDeviceCooperativeMatrixFeaturesKHR qc = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_KHR, NULL, VK_FALSE };
        q2.pNext = &qb; qb.pNext = &qr; qr.pNext = &qa; qa.pNext = &qp; qp.pNext = &qm; qm.pNext = &qc;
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
        }
        float prio = 1.0f;
        VkDeviceQueueCreateInfo qci = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, NULL, 0, 0, 1, &prio };
        const char *wanted[] = { VK_KHR_SWAPCHAIN_EXTENSION_NAME, VK_KHR_ACCELERATION_STRUCTURE_EXTENSION_NAME, VK_KHR_RAY_TRACING_PIPELINE_EXTENSION_NAME, VK_KHR_RAY_QUERY_EXTENSION_NAME, VK_KHR_DEFERRED_HOST_OPERATIONS_EXTENSION_NAME, VK_EXT_MESH_SHADER_EXTENSION_NAME, VK_KHR_COOPERATIVE_MATRIX_EXTENSION_NAME, VK_NV_COOPERATIVE_MATRIX_EXTENSION_NAME };
        const char *dexts[16];
        uint32_t ndext = 0;
        {
            uint32_t navail = 0;
            if (p_vkEnumerateDeviceExtensionProperties) p_vkEnumerateDeviceExtensionProperties(phys, NULL, &navail, NULL);
            static VkExtensionProperties avail[64];
            if (navail > 64) navail = 64;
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
