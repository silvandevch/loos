/*
 * Real MinGW-built KMDDOD (display-only) miniport fixture for loos-syshost.
 * Regenerate with tools/build_driver_fixtures.sh (generates the dxgkrnl
 * import library with dlltool).
 *
 * Follows the real registration model: DriverEntry fills a
 * KMDDOD_INITIALIZATION_DATA (dispmprt.h layout: Version@0, callbacks in
 * WDDM order, PresentDisplayOnly@256) and calls
 * DxgkInitializeDisplayOnlyDriver. StartDevice maps the BAR and stamps a
 * magic; QueryChildRelations reports one video-output child;
 * PresentDisplayOnly blits dirty rects from pSource into the BAR;
 * StopDevice stamps a second marker.
 */
#include <stddef.h>
typedef void *PVOID;
typedef long NTSTATUS;
typedef unsigned int ULONG;
typedef unsigned long long ULONG_PTR;
typedef unsigned short USHORT;
typedef long LONG;
typedef struct _UNICODE_STRING { USHORT Length; USHORT MaximumLength; const unsigned short *Buffer; } UNICODE_STRING, *PUNICODE_STRING;
typedef struct _DRIVER_OBJECT *PDRIVER_OBJECT;
#define NTAPI __attribute__((ms_abi))

__declspec(dllimport) NTSTATUS NTAPI DxgkInitializeDisplayOnlyDriver(PDRIVER_OBJECT, PUNICODE_STRING, PVOID);
__declspec(dllimport) PVOID NTAPI MmMapIoSpace(ULONG_PTR, ULONG_PTR, ULONG);
__declspec(dllimport) void *NTAPI memcpy(void *, const void *, size_t);

typedef struct _KMDDOD_INIT {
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
  PVOID DxgkDdiSetPalette;             /* 144 */
  PVOID DxgkDdiSetPointerPosition;     /* 152 */
  PVOID DxgkDdiSetPointerShape;        /* 160 */
  PVOID DxgkDdiEscape;                 /* 168 */
  PVOID DxgkDdiCollectDbgInfo;         /* 176 */
  PVOID DxgkDdiIsSupportedVidPn;       /* 184 */
  PVOID DxgkDdiRecommendFunctionalVidPn; /* 192 */
  PVOID DxgkDdiEnumVidPnCofuncModality;  /* 200 */
  PVOID DxgkDdiSetVidPnSourceVisibility; /* 208 */
  PVOID DxgkDdiCommitVidPn;            /* 216 */
  PVOID DxgkDdiUpdateActiveVidPnPresentPath; /* 224 */
  PVOID DxgkDdiRecommendMonitorModes;  /* 232 */
  PVOID DxgkDdiGetScanLine;            /* 240 */
  PVOID DxgkDdiQueryVidPnHWCapability; /* 248 */
  PVOID DxgkDdiPresentDisplayOnly;     /* 256 */
  PVOID _tail[8];
} KMDDOD_INIT;
_Static_assert(offsetof(KMDDOD_INIT, DxgkDdiPresentDisplayOnly) == 256, "KMDDOD layout");

/* DXGKARG_PRESENT_DISPLAYONLY (d3dkmddi.h). */
typedef struct _PRESENT_ARG {
  ULONG VidPnSourceId; ULONG _p0;
  unsigned char *pSource;
  ULONG BytesPerPixel;
  LONG Pitch;
  ULONG Flags;
  ULONG NumMoves; PVOID pMoves;
  ULONG NumDirtyRects; ULONG _p1;
  int *pDirtyRects;
  PVOID pfnProgress;
} PRESENT_ARG;
_Static_assert(sizeof(PRESENT_ARG) == 64, "present arg layout");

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
    d[0] = 1; /* ChildDeviceType = TypeVideoOutput @0 */
    d[6] = 0; /* ChildUid @24 */
  }
  return 0;
}
static NTSTATUS NTAPI MyQueryChildStatus(PVOID ctx, void *status, unsigned char nondestructive) {
  (void)ctx; (void)nondestructive;
  ((unsigned char *)status)[8] = 1; /* HotPlug.Connected */
  return 0;
}
static NTSTATUS NTAPI MyPresentDisplayOnly(PVOID ctx, PRESENT_ARG *arg) {
  ULONG i;
  (void)ctx;
  if (!g_fb || !arg) return (NTSTATUS)0xC0000001L;
  if (arg->NumDirtyRects == 0) return (NTSTATUS)0xC0000001L; /* harness always passes rects */
  for (i = 0; i < arg->NumDirtyRects; i++) {
    int l = arg->pDirtyRects[i * 4], t = arg->pDirtyRects[i * 4 + 1];
    int r = arg->pDirtyRects[i * 4 + 2], b = arg->pDirtyRects[i * 4 + 3];
    int y;
    for (y = t; y < b; y++) {
      memcpy((void *)(g_fb + y * arg->Pitch + l * (int)arg->BytesPerPixel),
             arg->pSource + y * arg->Pitch + l * (int)arg->BytesPerPixel,
             (size_t)(r - l) * arg->BytesPerPixel);
    }
  }
  return 0;
}

NTSTATUS NTAPI DriverEntry(PDRIVER_OBJECT drv, PUNICODE_STRING reg) {
  KMDDOD_INIT init = {0};
  init.Version = 0x11007; /* DXGKDDI_INTERFACE_VERSION (WDDM 3.3) */
  init.DxgkDdiAddDevice = (PVOID)MyAddDevice;
  init.DxgkDdiStartDevice = (PVOID)MyStartDevice;
  init.DxgkDdiStopDevice = (PVOID)MyStopDevice;
  init.DxgkDdiRemoveDevice = (PVOID)MyRemoveDevice;
  init.DxgkDdiQueryChildRelations = (PVOID)MyQueryChildRelations;
  init.DxgkDdiQueryChildStatus = (PVOID)MyQueryChildStatus;
  init.DxgkDdiPresentDisplayOnly = (PVOID)MyPresentDisplayOnly;
  return DxgkInitializeDisplayOnlyDriver(drv, reg, &init);
}
