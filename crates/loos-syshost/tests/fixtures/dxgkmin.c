/*
 * Real MinGW-built full WDDM miniport fixture (registration + lifecycle
 * slice) for loos-syshost tests. Regenerate with
 * tools/build_driver_fixtures.sh.
 *
 * DriverEntry fills DRIVER_INITIALIZATION_DATA (dispmprt.h head: Version,
 * AddDevice@8 ... QueryAdapterInfo@136) and calls DxgkInitialize.
 * StartDevice stamps the BAR magic; child queries behave as in
 * dxgkfull.c; StopDevice stamps a second marker. Render/DDI surface
 * beyond lifecycle is intentionally absent (host reports stubs).
 */
#include <stddef.h>
typedef void *PVOID;
typedef long NTSTATUS;
typedef unsigned int ULONG;
typedef unsigned long long ULONG_PTR;
typedef unsigned short USHORT;
typedef struct _UNICODE_STRING { USHORT Length; USHORT MaximumLength; const unsigned short *Buffer; } UNICODE_STRING, *PUNICODE_STRING;
typedef struct _DRIVER_OBJECT *PDRIVER_OBJECT;
#define NTAPI __attribute__((ms_abi))

__declspec(dllimport) NTSTATUS NTAPI DxgkInitialize(PDRIVER_OBJECT, PUNICODE_STRING, PVOID);
__declspec(dllimport) PVOID NTAPI MmMapIoSpace(ULONG_PTR, ULONG_PTR, ULONG);

typedef struct _DRIVER_INIT_HEAD {
  ULONG Version; ULONG _pad0;
  PVOID DxgkDdiAddDevice;              /* 8 */
  PVOID DxgkDdiStartDevice;            /* 16 */
  PVOID DxgkDdiStopDevice;             /* 24 */
  PVOID DxgkDdiRemoveDevice;           /* 32 */
  PVOID DxgkDdiDispatchIoRequest;      /* 40 */
  PVOID DxgkDdiInterruptRoutine;       /* 48 */
  PVOID DxgkDdiDpcRoutine;             /* 56 */
  PVOID DxgkDdiQueryChildRelations;    /* 64 */
  PVOID DxgkDdiQueryChildStatus;       /* 72 */
  PVOID DxgkDdiQueryDeviceDescriptor;  /* 80 */
  PVOID DxgkDdiSetPowerState;          /* 88 */
  PVOID DxgkDdiNotifyAcpiEvent;        /* 96 */
  PVOID DxgkDdiResetDevice;            /* 104 */
  PVOID DxgkDdiUnload;                 /* 112 */
  PVOID DxgkDdiQueryInterface;         /* 120 */
  PVOID DxgkDdiControlEtwLogging;      /* 128 */
  PVOID DxgkDdiQueryAdapterInfo;       /* 136 */
  PVOID DxgkDdiCreateDevice;           /* 144 */
  PVOID DxgkDdiCreateAllocation;       /* 152 */
  PVOID DxgkDdiDestroyAllocation;      /* 160 */
  PVOID _mid[32];                      /* 168..416: DescribeAllocation..RenderKm */
  PVOID DxgkDdiRender;                 /* 424 */
  PVOID DxgkDdiPresent;                /* 432 */
  PVOID _pad3[3];                      /* 440..456 */
  PVOID DxgkDdiCreateContext;          /* 464 */
  PVOID DxgkDdiDestroyContext;         /* 472 */
  PVOID _tail[8];
} DRIVER_INIT_HEAD;
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiQueryAdapterInfo) == 136, "full init head layout");
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiCreateAllocation) == 152, "CreateAllocation offset");
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiDestroyAllocation) == 160, "DestroyAllocation offset");
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiRender) == 424, "Render offset");
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiPresent) == 432, "Present offset");
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiCreateContext) == 464, "CreateContext offset");
_Static_assert(offsetof(DRIVER_INIT_HEAD, DxgkDdiDestroyContext) == 472, "DestroyContext offset");

static volatile unsigned char *g_fb;
static int g_adapter_ctx;

static NTSTATUS NTAPI MyAddDevice(PVOID pdo, PVOID *ctx) {
  (void)pdo;
  *ctx = &g_adapter_ctx;
  return 0;
}
static NTSTATUS NTAPI MyStartDevice(PVOID ctx, PVOID start_info, PVOID iface, ULONG *num_sources, ULONG *num_children) {
  (void)ctx; (void)start_info; (void)iface;
  *num_sources = 1;
  *num_children = 1;
  g_fb = (volatile unsigned char *)MmMapIoSpace(0xF8000000UL, 0x400000UL, 0);
  if (g_fb) *(unsigned int *)g_fb = 0x4C4F4F53u; /* "LOOS" */
  return 0;
}
static NTSTATUS NTAPI MyStopDevice(PVOID ctx) {
  (void)ctx;
  if (g_fb) *(unsigned int *)(g_fb + 4) = 0x5151;
  return 0;
}
static NTSTATUS NTAPI MyRemoveDevice(PVOID ctx) { (void)ctx; return 0; }
static NTSTATUS NTAPI MyQueryChildRelations(PVOID ctx, void *buf, ULONG size) {
  (void)ctx;
  if (size >= 28) {
    unsigned int *d = (unsigned int *)buf;
    d[0] = 1; /* TypeVideoOutput */
    d[6] = 0; /* ChildUid */
  }
  return 0;
}
static NTSTATUS NTAPI MyQueryChildStatus(PVOID ctx, void *status, unsigned char nondestructive) {
  (void)ctx; (void)nondestructive;
  ((unsigned char *)status)[8] = 1; /* Connected */
  return 0;
}

/* DXGKARG_QUERYADAPTERINFO: Type@0, OutputData@24, OutputDataSize@32. */
static NTSTATUS NTAPI MyQueryAdapterInfo(PVOID ctx, void *arg) {
  unsigned int *a = (unsigned int *)arg;
  (void)ctx;
  if (g_fb) *(unsigned int *)(g_fb + 20) = a[0];
  if (a[0] == 1 && a[6] != 0) { /* DXGKQAITYPE_DRIVERCAPS */
    unsigned int *out = (unsigned int *)(ULONG_PTR)*(unsigned long long *)((unsigned char *)arg + 24);
    out[0] = 0xD15EA5E5u;
    out[1] = 0x1234;
  }
  return 0;
}
/* DXGKARG_CREATEALLOCATION: NumAllocations@12, pAllocationInfo@16;
   DXGK_ALLOCATION_INFO stride 88, hAllocation out at +0x38. */
static NTSTATUS NTAPI MyCreateAllocation(PVOID ctx, void *arg) {
  unsigned char *a = (unsigned char *)arg;
  unsigned int num = *(unsigned int *)(a + 12);
  unsigned char *infos = *(unsigned char **)(a + 16);
  unsigned int i;
  (void)ctx;
  for (i = 0; i < num; i++)
    *(unsigned long long *)(infos + i * 88 + 0x38) = 0xA110C000ULL + i;
  if (g_fb) *(unsigned int *)(g_fb + 24) = num;
  return 0;
}
/* DXGKARG_DESTROYALLOCATION: NumAllocations@0. */
static NTSTATUS NTAPI MyDestroyAllocation(PVOID ctx, void *arg) {
  unsigned int num = *(unsigned int *)arg;
  (void)ctx;
  if (g_fb) *(unsigned int *)(g_fb + 28) = num;
  return 0;
}

static int g_device_obj;
/* DXGKARG_CREATEDEVICE: hDevice@0 (out), Flags@8. */
static NTSTATUS NTAPI MyCreateDevice(PVOID ctx, void *arg) {
  (void)ctx;
  *(PVOID *)arg = &g_device_obj;
  return 0;
}
/* DXGKARG_PRESENT (leading layout): pDmaBuffer@0 (in/out), DmaSize@8.
   Validates the command-buffer magic and stamps BAR[8]. */
static NTSTATUS NTAPI MyPresent(PVOID hctx, void *arg) {
  unsigned long long *a = (unsigned long long *)arg;
  unsigned char *dmabuf = (unsigned char *)(ULONG_PTR)a[0];
  unsigned int dmasize = (unsigned int)a[1];
  (void)hctx;
  if (dmabuf && dmasize >= 4 && *(unsigned int *)dmabuf == 0xC0FFEE01u && g_fb) {
    *(unsigned int *)(g_fb + 32) = 0x9E57;
    a[0] = (unsigned long long)(dmabuf + dmasize);
  }
  return 0;
}

static int g_context_obj;
/* DXGKARG_CREATECONTEXT: hContext@0 (out), ContextInfo.DmaBufferSize@36 (out). */
static NTSTATUS NTAPI MyCreateContext(PVOID hdevice, void *arg) {
  (void)hdevice;
  *(PVOID *)arg = &g_context_obj;
  *(unsigned int *)((unsigned char *)arg + 36) = 0x10000;
  if (g_fb) *(unsigned int *)(g_fb + 36) = 0xC057; /* BAR[9] */
  return 0;
}
static NTSTATUS NTAPI MyDestroyContext(PVOID hctx) {
  (void)hctx;
  if (g_fb) *(unsigned int *)(g_fb + 40) = 0xDEAD; /* BAR[10] */
  return 0;
}
/* DXGKARG_RENDER leading fields: pCommand@0, CommandLength@8, pDmaBuffer@16 (out). */
static NTSTATUS NTAPI MyRender(PVOID hctx, void *arg) {
  unsigned long long *a = (unsigned long long *)arg;
  unsigned char *cmd = (unsigned char *)(ULONG_PTR)a[0];
  unsigned int cmdlen = *(unsigned int *)((unsigned char *)arg + 8);
  (void)hctx;
  if (cmd && cmdlen >= 4 && *(unsigned int *)cmd == 0xC0FFEE02u && g_fb) {
    *(unsigned int *)(g_fb + 44) = 0x9E57; /* BAR[11] */
    *(unsigned int *)((unsigned char *)(ULONG_PTR)a[2]) = 0xD1A0;
    a[2] = (unsigned long long)((unsigned char *)(ULONG_PTR)a[2] + 8);
  }
  return 0;
}

NTSTATUS NTAPI DriverEntry(PDRIVER_OBJECT drv, PUNICODE_STRING reg) {
  DRIVER_INIT_HEAD init = {0};
  init.Version = 0x11007;
  init.DxgkDdiAddDevice = (PVOID)MyAddDevice;
  init.DxgkDdiStartDevice = (PVOID)MyStartDevice;
  init.DxgkDdiStopDevice = (PVOID)MyStopDevice;
  init.DxgkDdiRemoveDevice = (PVOID)MyRemoveDevice;
  init.DxgkDdiQueryChildRelations = (PVOID)MyQueryChildRelations;
  init.DxgkDdiQueryChildStatus = (PVOID)MyQueryChildStatus;
  init.DxgkDdiQueryAdapterInfo = (PVOID)MyQueryAdapterInfo;
  init.DxgkDdiCreateDevice = (PVOID)MyCreateDevice;
  init.DxgkDdiCreateAllocation = (PVOID)MyCreateAllocation;
  init.DxgkDdiDestroyAllocation = (PVOID)MyDestroyAllocation;
  init.DxgkDdiPresent = (PVOID)MyPresent;
  init.DxgkDdiCreateContext = (PVOID)MyCreateContext;
  init.DxgkDdiDestroyContext = (PVOID)MyDestroyContext;
  init.DxgkDdiRender = (PVOID)MyRender;
  return DxgkInitialize(drv, reg, &init);
}
