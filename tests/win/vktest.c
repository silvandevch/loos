/* Vulkan 1.4 test (vulkan-1.dll loaded with LoadLibraryA, functions resolved with
 * GetProcAddress - the loader pattern every real Vulkan app uses): a coloured triangle
 * drawn through a render pass + swapchain, presented to the window. The shaders come from
 * shaders/tri.vert + tri.frag (see tri_spv.h). Build:
 *   x86_64-w64-mingw32-gcc -O2 -o vktest.exe vktest.c
 */
#include <windows.h>
#include <stdint.h>
#include <string.h>
#include "tri_spv.h"

typedef uint32_t VkResult; typedef uint32_t VkBool32; typedef uint64_t VkDeviceSize;
typedef void *VkInstance, *VkPhysicalDevice, *VkDevice, *VkQueue, *VkSurfaceKHR, *VkSwapchainKHR,
    *VkImage, *VkImageView, *VkBuffer, *VkDeviceMemory, *VkShaderModule, *VkPipeline,
    *VkPipelineLayout, *VkRenderPass, *VkFramebuffer, *VkCommandPool, *VkCommandBuffer,
    *VkSemaphore, *VkFence;
#define VK_OK 0
#define VK_MAKE_VERSION(mj, mi, pa) (((uint32_t)(mj) << 22) | ((uint32_t)(mi) << 12) | (uint32_t)(pa))
#define CHECK(expr) do { VkResult _r = (expr); if (_r != VK_OK) { char _b[96]; wsprintfA(_b, "%s failed: %d", #expr, (int)_r); MessageBoxA(0, _b, "vktest", MB_OK); PostQuitMessage(1); return; } } while (0)

typedef struct { int sType; const void *pNext; const char *pName; uint32_t ver, engVer, apiVersion; } VkAppInfo;
typedef struct { int sType; const void *pNext; uint32_t flags; const VkAppInfo *pApp; uint32_t layerCount; const char *const *layers; uint32_t extCount; const char *const *exts; } VkInstanceCI;
typedef struct { int sType; const void *pNext; uint32_t flags, family, count; const float *prio; } VkQueueCI;
typedef struct { int sType; const void *pNext; uint32_t flags, qCount; const VkQueueCI *pQueues; uint32_t layerCount; const char *const *layers; uint32_t extCount; const char *const *exts; const void *pEnabledFeatures; } VkDeviceCI;
typedef struct { uint32_t minCount, maxCount, curW, curH, minW, minH, maxW, maxH; } VkCapsHead;
typedef struct { int sType; const void *pNext; uint32_t flags; VkSurfaceKHR surface; uint32_t minCount, format, colorSpace, w, h, layers, usage, sharing, qCount; const uint32_t *pQ; uint32_t preTransform, compositeAlpha, presentMode; VkBool32 clipped; VkSwapchainKHR old; } VkSwapCI;
typedef struct { int sType; const void *pNext; uint32_t flags; VkDeviceSize size; uint32_t usage, sharing, qCount; const uint32_t *pQ; } VkBufferCI;
typedef struct { int sType; const void *pNext; VkDeviceSize size; uint32_t typeIndex; } VkMemCI;
typedef struct { int sType; const void *pNext; uint32_t flags; VkImage image; uint32_t viewType, format; uint32_t components[4]; uint32_t aspect, baseLevel, levelCount, baseLayer, layerCount; } VkViewCI;
typedef struct { int sType; const void *pNext; uint32_t flags; size_t codeSize; const uint32_t *pCode; } VkShaderCI;
typedef struct { int sType; const void *pNext; uint32_t flags, stage; VkShaderModule module; const char *pName; const void *pSpec; } VkStageCI;
typedef struct { uint32_t binding, stride, rate; } VkBindDesc;
typedef struct { uint32_t location, binding, format, offset; } VkAttrDesc;
typedef struct { int sType; const void *pNext; uint32_t flags, bindCount; const VkBindDesc *binds; uint32_t attrCount; const VkAttrDesc *attrs; } VkVIState;
typedef struct { int sType; const void *pNext; uint32_t flags, topology, restart; } VkIAState;
typedef struct { int sType; const void *pNext; uint32_t flags, vpCount; const void *pVps; uint32_t scCount; const void *pSc; } VkVPState;
typedef struct { int sType; const void *pNext; uint32_t flags, depthClamp, discard, polyMode, cull, front; VkBool32 bias; float biasC, biasClamp, biasSlope, lineWidth; } VkRasterState;
typedef struct { VkBool32 blend; uint32_t sCol, dCol, opCol, sAlp, dAlp, opAlp, mask; } VkBlendAtt;
typedef struct { int sType; const void *pNext; uint32_t flags, logicEnable, logicOp, attCount; const VkBlendAtt *pAtts; float constants[4]; } VkBlendState;
typedef struct { int sType; const void *pNext; uint32_t flags, stageCount; const VkStageCI *pStages; const VkVIState *pVI; const VkIAState *pIA; const void *pTess; const VkVPState *pVP; const VkRasterState *pRaster; const void *pMS; const void *pDS; const VkBlendState *pBlend; const void *pDyn; VkPipelineLayout layout; VkRenderPass rp; uint32_t subpass; VkPipeline base; int32_t baseIdx; } VkGraphicsCI;
typedef struct { int sType; const void *pNext; uint32_t flags, format, samples, loadOp, storeOp, stencilLoad, stencilStore, initial, final; } VkAttDesc;
typedef struct { uint32_t attachment, layout; } VkAttRef;
typedef struct { uint32_t flags, bindPoint, inCount; const VkAttRef *pIn; uint32_t colCount; const VkAttRef *pCol; const VkAttRef *pResolve; const VkAttRef *pDepth; uint32_t preserveCount; const uint32_t *pPreserve; } VkSubpass;
typedef struct { int sType; const void *pNext; uint32_t flags, attCount; const VkAttDesc *pAtts; uint32_t subCount; const VkSubpass *pSubs; uint32_t depCount; const void *pDeps; } VkRenderPassCI;
typedef union { float f[4]; uint32_t u[4]; } VkClearValue;
typedef struct { int sType; const void *pNext; VkRenderPass rp; VkFramebuffer fb; int ox, oy; uint32_t w, h; uint32_t clearCount; const VkClearValue *pClears; } VkRPBegin;
typedef struct { int sType; const void *pNext; uint32_t flags, attCount; const VkImageView *pAtts; VkRenderPass rp; uint32_t w, h, layers; } VkFBCI;
typedef struct { int sType; const void *pNext; uint32_t flags, family; } VkPoolCI;
typedef struct { int sType; const void *pNext; VkCommandPool pool; uint32_t level, count; } VkCmdAlloc;
typedef struct { int sType; const void *pNext; uint32_t flags; const void *pInherit; } VkCmdBegin;
typedef struct { int sType; const void *pNext; const void *pNext2; uint32_t waitCount; const VkSemaphore *pWaits; const uint64_t *pStages; uint32_t cmdCount; const VkCommandBuffer *pCmds; uint32_t sigCount; const VkSemaphore *pSigs; } VkSubmit;
typedef struct { int sType; const void *pNext; uint32_t flags; HWND hwnd; } VkWinSurf;
typedef struct { int sType; const void *pNext; uint32_t waitCount; const VkSemaphore *pWaits; uint32_t swapCount; const VkSwapchainKHR *pSwaps; const uint32_t *pIdx; VkResult *pResults; } VkPresent;

static HINSTANCE hVk;
#define PFN_(name) static __typeof__(&name) name
/* resolved in start() */
static VkResult (*p_vkCreateInstance)(const VkInstanceCI *, const void *, VkInstance *);
static VkResult (*p_vkEnumeratePhysicalDevices)(VkInstance, uint32_t *, VkPhysicalDevice *);
static VkResult (*p_vkCreateDevice)(VkPhysicalDevice, const VkDeviceCI *, const void *, VkDevice *);
static void (*p_vkGetDeviceQueue)(VkDevice, uint32_t, uint32_t, VkQueue *);
static VkResult (*p_vkCreateWin32SurfaceKHR)(VkInstance, const VkWinSurf *, const void *, VkSurfaceKHR *);
static VkResult (*p_vkGetPhysicalDeviceSurfaceSupportKHR)(VkPhysicalDevice, uint32_t, VkSurfaceKHR, VkBool32 *);
static VkResult (*p_vkGetPhysicalDeviceSurfaceCapabilitiesKHR)(VkPhysicalDevice, VkSurfaceKHR, void *);
static VkResult (*p_vkCreateSwapchainKHR)(VkDevice, const VkSwapCI *, const void *, VkSwapchainKHR *);
static VkResult (*p_vkGetSwapchainImagesKHR)(VkDevice, VkSwapchainKHR, uint32_t *, VkImage *);
static VkResult (*p_vkAcquireNextImageKHR)(VkDevice, VkSwapchainKHR, uint64_t, VkSemaphore, VkFence, uint32_t *);
static VkResult (*p_vkQueuePresentKHR)(VkQueue, const VkPresent *);
static VkResult (*p_vkCreateImageView)(VkDevice, const VkViewCI *, const void *, VkImageView *);
static VkResult (*p_vkCreateBuffer)(VkDevice, const VkBufferCI *, const void *, VkBuffer *);
static VkResult (*p_vkAllocateMemory)(VkDevice, const VkMemCI *, const void *, VkDeviceMemory *);
static VkResult (*p_vkBindBufferMemory)(VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize);
static VkResult (*p_vkMapMemory)(VkDevice, VkDeviceMemory, VkDeviceSize, VkDeviceSize, void **);
static void (*p_vkUnmapMemory)(VkDevice, VkDeviceMemory);
static VkResult (*p_vkCreateShaderModule)(VkDevice, const VkShaderCI *, const void *, VkShaderModule *);
static VkResult (*p_vkCreatePipelineLayout)(VkDevice, const void *, const void *, VkPipelineLayout *);
static VkResult (*p_vkCreateGraphicsPipelines)(VkDevice, void *, uint32_t, const VkGraphicsCI *, const void *, VkPipeline *);
static VkResult (*p_vkCreateRenderPass)(VkDevice, const VkRenderPassCI *, const void *, VkRenderPass *);
static VkResult (*p_vkCreateFramebuffer)(VkDevice, const void *, const void *, VkFramebuffer *);
static VkResult (*p_vkCreateCommandPool)(VkDevice, const VkPoolCI *, const void *, VkCommandPool *);
static VkResult (*p_vkAllocateCommandBuffers)(VkDevice, const VkCmdAlloc *, VkCommandBuffer *);
static VkResult (*p_vkBeginCommandBuffer)(VkCommandBuffer, const VkCmdBegin *);
static VkResult (*p_vkEndCommandBuffer)(VkCommandBuffer);
static void (*p_vkCmdBeginRenderPass)(VkCommandBuffer, const VkRPBegin *, uint32_t);
static void (*p_vkCmdBindPipeline)(VkCommandBuffer, uint32_t, VkPipeline);
static void (*p_vkCmdBindVertexBuffers)(VkCommandBuffer, uint32_t, uint32_t, const VkBuffer *, const VkDeviceSize *);
static void (*p_vkCmdPushConstants)(VkCommandBuffer, VkPipelineLayout, uint32_t, uint32_t, uint32_t, const void *);
static void (*p_vkCmdDraw)(VkCommandBuffer, uint32_t, uint32_t, uint32_t, uint32_t);
static void (*p_vkCmdEndRenderPass)(VkCommandBuffer);
static VkResult (*p_vkCreateSemaphore)(VkDevice, const void *, const void *, VkSemaphore *);
static VkResult (*p_vkCreateFence)(VkDevice, const void *, const void *, VkFence *);
static VkResult (*p_vkQueueSubmit)(VkQueue, uint32_t, const VkSubmit *, VkFence);
static VkResult (*p_vkGetPhysicalDeviceSurfaceFormatsKHR)(VkPhysicalDevice, VkSurfaceKHR, uint32_t *, void *);

static HWND win; static VkDevice dev; static VkQueue queue; static VkSwapchainKHR swap;
static VkFramebuffer fb; static VkCommandBuffer cmd; static VkPipelineLayout layout;
static VkSemaphore sem; static VkFence fence; static int frames;

static FARPROC gp(const char *n) { return GetProcAddress(hVk, n); }

static void draw(void)
{
    uint32_t idx = 0;
    CHECK(p_vkAcquireNextImageKHR(dev, swap, ~0ull, sem, 0, &idx));
    CHECK(p_vkBeginCommandBuffer(cmd, &(VkCmdBegin) { .sType = 42 }));
    VkClearValue clear = { { 0.08f, 0.10f, 0.22f, 1.0f } };
    VkRPBegin begin = { 0 }; begin.sType = 43; begin.fb = fb; begin.w = 400; begin.h = 300; begin.clearCount = 1; begin.pClears = &clear;
    extern VkRenderPass g_rp; begin.rp = g_rp;
    p_vkCmdBeginRenderPass(cmd, &begin, 0);
    extern VkPipeline g_pipe; p_vkCmdBindPipeline(cmd, 0, g_pipe);
    extern VkBuffer g_vb; VkDeviceSize off = 0; p_vkCmdBindVertexBuffers(cmd, 0, 1, &g_vb, &off);
    float mvp[16] = { 1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1 };
    p_vkCmdPushConstants(cmd, layout, 0x11, 0, sizeof mvp, mvp);
    p_vkCmdDraw(cmd, 3, 1, 0, 0);
    p_vkCmdEndRenderPass(cmd);
    CHECK(p_vkEndCommandBuffer(cmd));
    VkSemaphore waits[1] = { sem }; uint64_t stages[1] = { 0x400 }; VkSemaphore sigs[1] = { sem };
    VkSubmit submit = { 0 }; submit.sType = 4; submit.waitCount = 1; submit.pWaits = waits; submit.pStages = stages;
    submit.cmdCount = 1; submit.pCmds = &cmd; submit.sigCount = 1; submit.pSigs = sigs;
    CHECK(p_vkQueueSubmit(queue, 1, &submit, fence));
    VkSwapchainKHR swaps[1] = { swap }; uint32_t idxs[1] = { idx }; VkResult results[1];
    VkPresent present = { 0 }; present.sType = 1000001001; present.swapCount = 1; present.pSwaps = swaps; present.pIdx = idxs; present.pResults = results;
    CHECK(p_vkQueuePresentKHR(queue, &present));
    if (++frames >= 3) PostQuitMessage(0);
}

VkRenderPass g_rp; VkPipeline g_pipe; VkBuffer g_vb;

static LRESULT CALLBACK proc(HWND h, UINT m, WPARAM w, LPARAM l)
{
    if (m == WM_PAINT) { PAINTSTRUCT ps; BeginPaint(h, &ps); EndPaint(h, &ps); draw(); return 0; }
    if (m == WM_DESTROY) { PostQuitMessage(0); return 0; }
    return DefWindowProcW(h, m, w, l);
}

void start(void)
{
    hVk = LoadLibraryA("vulkan-1.dll");
    if (!hVk) { MessageBoxA(0, "vulkan-1.dll not found", "vktest", MB_OK); ExitProcess(1); }
    p_vkCreateInstance = (void *)gp("vkCreateInstance");
    p_vkEnumeratePhysicalDevices = (void *)gp("vkEnumeratePhysicalDevices");
    p_vkCreateDevice = (void *)gp("vkCreateDevice");
    p_vkGetDeviceQueue = (void *)gp("vkGetDeviceQueue");
    p_vkCreateWin32SurfaceKHR = (void *)gp("vkCreateWin32SurfaceKHR");
    p_vkGetPhysicalDeviceSurfaceSupportKHR = (void *)gp("vkGetPhysicalDeviceSurfaceSupportKHR");
    p_vkGetPhysicalDeviceSurfaceCapabilitiesKHR = (void *)gp("vkGetPhysicalDeviceSurfaceCapabilitiesKHR");
    p_vkCreateSwapchainKHR = (void *)gp("vkCreateSwapchainKHR");
    p_vkGetSwapchainImagesKHR = (void *)gp("vkGetSwapchainImagesKHR");
    p_vkAcquireNextImageKHR = (void *)gp("vkAcquireNextImageKHR");
    p_vkQueuePresentKHR = (void *)gp("vkQueuePresentKHR");
    p_vkCreateImageView = (void *)gp("vkCreateImageView");
    p_vkCreateBuffer = (void *)gp("vkCreateBuffer");
    p_vkAllocateMemory = (void *)gp("vkAllocateMemory");
    p_vkBindBufferMemory = (void *)gp("vkBindBufferMemory");
    p_vkMapMemory = (void *)gp("vkMapMemory");
    p_vkUnmapMemory = (void *)gp("vkUnmapMemory");
    p_vkCreateShaderModule = (void *)gp("vkCreateShaderModule");
    p_vkCreatePipelineLayout = (void *)gp("vkCreatePipelineLayout");
    p_vkCreateGraphicsPipelines = (void *)gp("vkCreateGraphicsPipelines");
    p_vkCreateRenderPass = (void *)gp("vkCreateRenderPass");
    p_vkCreateFramebuffer = (void *)gp("vkCreateFramebuffer");
    p_vkCreateCommandPool = (void *)gp("vkCreateCommandPool");
    p_vkAllocateCommandBuffers = (void *)gp("vkAllocateCommandBuffers");
    p_vkBeginCommandBuffer = (void *)gp("vkBeginCommandBuffer");
    p_vkEndCommandBuffer = (void *)gp("vkEndCommandBuffer");
    p_vkCmdBeginRenderPass = (void *)gp("vkCmdBeginRenderPass");
    p_vkCmdBindPipeline = (void *)gp("vkCmdBindPipeline");
    p_vkCmdBindVertexBuffers = (void *)gp("vkCmdBindVertexBuffers");
    p_vkCmdPushConstants = (void *)gp("vkCmdPushConstants");
    p_vkCmdDraw = (void *)gp("vkCmdDraw");
    p_vkCmdEndRenderPass = (void *)gp("vkCmdEndRenderPass");
    p_vkCreateSemaphore = (void *)gp("vkCreateSemaphore");
    p_vkCreateFence = (void *)gp("vkCreateFence");
    p_vkQueueSubmit = (void *)gp("vkQueueSubmit");
    p_vkGetPhysicalDeviceSurfaceFormatsKHR = (void *)gp("vkGetPhysicalDeviceSurfaceFormatsKHR");

    WNDCLASSW c = { 0 }; c.lpfnWndProc = proc; c.lpszClassName = L"LoVk"; RegisterClassW(&c);
    win = CreateWindowExW(0, L"LoVk", L"Vulkan on LoOS (software)", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 200, 120, 408, 330, 0, 0, 0, 0);

    VkResult (*p_vkEnumerateInstanceVersion)(uint32_t *) = (void *)gp("vkEnumerateInstanceVersion");
    uint32_t apiVersion = 0;
    if (p_vkEnumerateInstanceVersion) p_vkEnumerateInstanceVersion(&apiVersion);
    const char *exts[2] = { "VK_KHR_surface", "VK_KHR_win32_surface" };
    VkAppInfo app = { 0 }; app.sType = 0; app.apiVersion = apiVersion ? apiVersion : VK_MAKE_VERSION(1, 4, 371);
    VkInstanceCI ici = { 0 }; ici.sType = 1; ici.pApp = &app; ici.extCount = 2; ici.exts = exts;
    VkInstance inst = 0; CHECK(p_vkCreateInstance(&ici, 0, &inst));
    uint32_t ndev = 1; VkPhysicalDevice phys = 0;
    CHECK(p_vkEnumeratePhysicalDevices(inst, &ndev, &phys));
    float prio = 1.0f;
    VkQueueCI qci = { 0 }; qci.sType = 2; qci.family = 0; qci.count = 1; qci.prio = &prio;
    const char *dexts[1] = { "VK_KHR_swapchain" };
    VkDeviceCI dci = { 0 }; dci.sType = 3; dci.qCount = 1; dci.pQueues = &qci; dci.extCount = 1; dci.exts = dexts;
    CHECK(p_vkCreateDevice(phys, &dci, 0, &dev));
    p_vkGetDeviceQueue(dev, 0, 0, &queue);

    VkWinSurf surf = { 0 }; surf.sType = 1000009000; surf.hwnd = win;
    VkSurfaceKHR surface = 0; CHECK(p_vkCreateWin32SurfaceKHR(inst, &surf, 0, &surface));
    VkBool32 supported = 0; CHECK(p_vkGetPhysicalDeviceSurfaceSupportKHR(phys, 0, surface, &supported));
    struct { uint32_t minC, maxC, curW, curH, minW, minH, maxW, maxH, layers, transforms, curTransform, alpha, usage; } caps;
    memset(&caps, 0, sizeof caps);
    CHECK(p_vkGetPhysicalDeviceSurfaceCapabilitiesKHR(phys, surface, &caps));
    uint32_t fmtCount = 2; uint32_t fmts[2][2];
    CHECK(p_vkGetPhysicalDeviceSurfaceFormatsKHR(phys, surface, &fmtCount, fmts));
    uint32_t format = fmts[0][0];
    VkSwapCI sci = { 0 }; sci.sType = 1000001000; sci.surface = surface; sci.minCount = 2; sci.format = format;
    sci.w = caps.curW; sci.h = caps.curH; sci.layers = 1; sci.usage = 0x12; sci.preTransform = 1; sci.compositeAlpha = 1; sci.presentMode = 2; sci.clipped = 1;
    CHECK(p_vkCreateSwapchainKHR(dev, &sci, 0, &swap));
    uint32_t nImg = 4; VkImage images[4];
    CHECK(p_vkGetSwapchainImagesKHR(dev, swap, &nImg, images));

    VkViewCI vci = { 0 }; vci.sType = 15; vci.image = images[0]; vci.viewType = 1; vci.format = format;
    vci.aspect = 1; vci.levelCount = 1; vci.layerCount = 1;
    VkImageView view = 0; CHECK(p_vkCreateImageView(dev, &vci, 0, &view));

    VkAttDesc att = { 0 }; att.format = format; att.samples = 1; att.loadOp = 1; att.storeOp = 0; att.stencilLoad = 0; att.stencilStore = 0; att.final = 1000001002;
    VkAttRef ref = { 0, 2 };
    VkSubpass sub = { 0 }; sub.colCount = 1; sub.pCol = &ref;
    VkRenderPassCI rpci = { 0 }; rpci.sType = 38; rpci.attCount = 1; rpci.pAtts = &att; rpci.subCount = 1; rpci.pSubs = &sub;
    CHECK(p_vkCreateRenderPass(dev, &rpci, 0, &g_rp));
    VkFramebuffer fbci_dummy = 0; (void)fbci_dummy;
    struct { int sType; const void *pNext; uint32_t flags; VkRenderPass rp; uint32_t attCount; const VkImageView *pAtts; uint32_t w, h, layers; } fbci = { 0 };
    fbci.sType = 37; fbci.rp = g_rp; fbci.attCount = 1; fbci.pAtts = &view; fbci.w = caps.curW; fbci.h = caps.curH; fbci.layers = 1;
    CHECK(p_vkCreateFramebuffer(dev, (const void *)&fbci, 0, &fb));

    VkShaderCI smv = { 0 }; smv.sType = 16; smv.codeSize = sizeof TRI_VERT_SPV; smv.pCode = TRI_VERT_SPV;
    VkShaderModule vertMod = 0; CHECK(p_vkCreateShaderModule(dev, &smv, 0, &vertMod));
    VkShaderCI smf = { 0 }; smf.sType = 16; smf.codeSize = sizeof TRI_FRAG_SPV; smf.pCode = TRI_FRAG_SPV;
    VkShaderModule fragMod = 0; CHECK(p_vkCreateShaderModule(dev, &smf, 0, &fragMod));

    static const float verts[18] = { -0.8f,-0.8f,0, 1,0,0, 0.8f,-0.8f,0, 0,1,0, 0,0.8f,0, 0,0,1 };
    VkBufferCI vbci = { 0 }; vbci.sType = 12; vbci.size = sizeof verts; vbci.usage = 0x81;
    CHECK(p_vkCreateBuffer(dev, &vbci, 0, &g_vb));
    VkMemCI memci = { 0 }; memci.sType = 5; memci.size = sizeof verts; memci.typeIndex = 1;
    VkDeviceMemory vmem = 0; CHECK(p_vkAllocateMemory(dev, &memci, 0, &vmem));
    CHECK(p_vkBindBufferMemory(dev, g_vb, vmem, 0));
    void *mapped = 0; CHECK(p_vkMapMemory(dev, vmem, 0, sizeof verts, &mapped));
    memcpy(mapped, verts, sizeof verts);
    p_vkUnmapMemory(dev, vmem);

    struct { int sType; const void *pNext; uint32_t flags, setCount; const void *pSets; uint32_t rangeCount; const void *pRanges; } lci = { 0 };
    lci.sType = 30;
    CHECK(p_vkCreatePipelineLayout(dev, (const void *)&lci, 0, &layout));

    VkStageCI stages[2] = { { 0 }, { 0 } };
    stages[0].sType = 18; stages[0].stage = 0x1; stages[0].module = vertMod; stages[0].pName = "main";
    stages[1].sType = 18; stages[1].stage = 0x10; stages[1].module = fragMod; stages[1].pName = "main";
    VkBindDesc bind = { 0, 24, 0 };
    VkAttrDesc attrs[2] = { { 0, 0, 106, 0 }, { 1, 0, 106, 12 } };
    VkVIState vi = { 0 }; vi.sType = 19; vi.bindCount = 1; vi.binds = &bind; vi.attrCount = 2; vi.attrs = attrs;
    VkIAState ia = { 0 }; ia.sType = 20; ia.topology = 3;
    VkVPState vp = { 0 }; vp.sType = 22;
    VkRasterState rz = { 0 }; rz.sType = 23; rz.lineWidth = 1.0f;
    VkBlendAtt batt = { 0 }; batt.mask = 0xf;
    VkBlendState cb = { 0 }; cb.sType = 26; cb.attCount = 1; cb.pAtts = &batt;
    VkGraphicsCI gpi = { 0 }; gpi.sType = 28; gpi.stageCount = 2; gpi.pStages = stages; gpi.pVI = &vi; gpi.pIA = &ia;
    gpi.pVP = &vp; gpi.pRaster = &rz; gpi.pBlend = &cb; gpi.layout = layout; gpi.rp = g_rp;
    CHECK(p_vkCreateGraphicsPipelines(dev, 0, 1, &gpi, 0, &g_pipe));

    VkPoolCI poolci = { 0 }; poolci.sType = 39;
    VkCommandPool pool = 0; CHECK(p_vkCreateCommandPool(dev, &poolci, 0, &pool));
    VkCmdAlloc alloc = { 0 }; alloc.sType = 40; alloc.pool = pool; alloc.level = 0; alloc.count = 1;
    CHECK(p_vkAllocateCommandBuffers(dev, &alloc, &cmd));

    struct { int sType; const void *pNext; uint32_t flags; } semci = { 9, 0, 0 };
    CHECK(p_vkCreateSemaphore(dev, &semci, 0, &sem));
    struct { int sType; const void *pNext; uint32_t flags; } fenceci = { 8, 0, 0 };
    CHECK(p_vkCreateFence(dev, &fenceci, 0, &fence));

    ShowWindow(win, 1); draw();
    MSG m; while (GetMessageW(&m, 0, 0, 0) > 0) { TranslateMessage(&m); DispatchMessageW(&m); }
    ExitProcess(0);
}
