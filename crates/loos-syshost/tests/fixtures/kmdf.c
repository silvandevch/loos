/*
 * Real MinGW-built KMDF driver fixture for loos-syshost tests.
 * Regenerate with tools/build_driver_fixtures.sh (which also generates
 * the wdfldr.sys import library with dlltool).
 *
 * This host has no WDK KMDF headers, so the handful of PFNs used are
 * declared here with their canonical KMDF 1.15 function-table indexes
 * (wdffuncenum.h) and real struct layouts (wdfdriver.h / wdfio.h /
 * wdfdevice.h), and the driver follows the standard KMDF glue pattern:
 * WdfVersionBind fills the table + driver globals, then every framework
 * call goes through WdfFunctions[idx] with the globals first — exactly
 * like a WDK-built binary. The device name is embedded by the host's
 * device-init token in this harness (real drivers call
 * WdfDeviceInitAssignName, an additional table slot).
 */
#include <stddef.h>
#include <wchar.h>

typedef void *PVOID;
typedef long NTSTATUS;
typedef unsigned int ULONG;
typedef unsigned long long ULONG_PTR;
typedef unsigned short USHORT;
typedef unsigned char UCHAR;
typedef struct _UNICODE_STRING { USHORT Length; USHORT MaximumLength; const wchar_t *Buffer; } UNICODE_STRING, *PUNICODE_STRING;
typedef struct _DRIVER_OBJECT *PDRIVER_OBJECT;
#define NTAPI __attribute__((ms_abi))

typedef PVOID PWDF_DRIVER_GLOBALS;
typedef PVOID WDFDRIVER;
typedef PVOID WDFDEVICE;
typedef PVOID WDFQUEUE;
typedef PVOID WDFREQUEST;
typedef PVOID PWDFDEVICE_INIT;
typedef PVOID PWDF_OBJECT_ATTRIBUTES;
typedef struct _CM_PARTIAL_RESOURCE_LIST *PCM_PARTIAL_RESOURCE_LIST;

typedef NTSTATUS (NTAPI *PFN_WDF_DRIVER_CREATE)(PWDF_DRIVER_GLOBALS, PDRIVER_OBJECT, PUNICODE_STRING, PWDF_OBJECT_ATTRIBUTES, const void *Config, WDFDRIVER *);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_CREATE)(PWDF_DRIVER_GLOBALS, PWDFDEVICE_INIT, PWDF_OBJECT_ATTRIBUTES, WDFDEVICE *);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_CREATE_SYMBOLIC_LINK)(PWDF_DRIVER_GLOBALS, WDFDEVICE, PUNICODE_STRING);
typedef NTSTATUS (NTAPI *PFN_WDF_IO_QUEUE_CREATE)(PWDF_DRIVER_GLOBALS, WDFDEVICE, const void *Config, PWDF_OBJECT_ATTRIBUTES, WDFQUEUE *);
typedef NTSTATUS (NTAPI *PFN_WDF_REQUEST_COMPLETE)(PWDF_DRIVER_GLOBALS, WDFREQUEST, NTSTATUS);
typedef NTSTATUS (NTAPI *PFN_WDF_REQUEST_COMPLETE_WITH_INFORMATION)(PWDF_DRIVER_GLOBALS, WDFREQUEST, NTSTATUS, ULONG_PTR);
typedef NTSTATUS (NTAPI *PFN_WDF_REQUEST_RETRIEVE_INPUT_BUFFER)(PWDF_DRIVER_GLOBALS, WDFREQUEST, size_t, PVOID *, size_t *);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_INIT_SET_PNP_POWER_CALLBACKS)(PWDF_DRIVER_GLOBALS, PWDFDEVICE_INIT, const void *);
typedef ULONG (NTAPI *PFN_WDF_CM_RESOURCE_LIST_GET_COUNT)(PWDF_DRIVER_GLOBALS, PCM_PARTIAL_RESOURCE_LIST);
typedef void *(NTAPI *PFN_WDF_CM_RESOURCE_LIST_GET_DESCRIPTOR)(PWDF_DRIVER_GLOBALS, PCM_PARTIAL_RESOURCE_LIST, ULONG);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_INIT_ASSIGN_NAME)(PWDF_DRIVER_GLOBALS, PWDFDEVICE_INIT, PUNICODE_STRING);
typedef WDFDEVICE (NTAPI *PFN_WDF_IO_QUEUE_GET_DEVICE)(PWDF_DRIVER_GLOBALS, WDFQUEUE);
typedef WDFQUEUE (NTAPI *PFN_WDF_REQUEST_GET_IO_QUEUE)(PWDF_DRIVER_GLOBALS, WDFREQUEST);
typedef PVOID (NTAPI *PFN_WDF_OBJECT_GET_TYPED_CONTEXT_WORKER)(PWDF_DRIVER_GLOBALS, PVOID, const void *);
typedef NTSTATUS (NTAPI *PFN_WDF_OBJECT_ALLOCATE_CONTEXT)(PWDF_DRIVER_GLOBALS, PVOID, const void *, PVOID *);
typedef NTSTATUS (NTAPI *PFN_WDF_SPINLOCK_CREATE)(PWDF_DRIVER_GLOBALS, PVOID, PVOID *);
typedef void (NTAPI *PFN_WDF_SPINLOCK_ACQUIRE)(PWDF_DRIVER_GLOBALS, PVOID);
typedef void (NTAPI *PFN_WDF_SPINLOCK_RELEASE)(PWDF_DRIVER_GLOBALS, PVOID);
typedef unsigned char BOOLEAN_;
typedef void (NTAPI *PFN_WDF_TIMER_FUNC)(PVOID Timer);
typedef NTSTATUS (NTAPI *PFN_WDF_TIMER_CREATE)(PWDF_DRIVER_GLOBALS, const void *, PVOID, PVOID *);
typedef BOOLEAN_ (NTAPI *PFN_WDF_TIMER_START)(PWDF_DRIVER_GLOBALS, PVOID, long long);
typedef BOOLEAN_ (NTAPI *PFN_WDF_TIMER_STOP)(PWDF_DRIVER_GLOBALS, PVOID, BOOLEAN_);
typedef void (NTAPI *PFN_WDF_DPC_FUNC)(PVOID Dpc, PVOID Argument);
typedef NTSTATUS (NTAPI *PFN_WDF_DPC_CREATE)(PWDF_DRIVER_GLOBALS, const void *, PVOID, PVOID *);
typedef BOOLEAN_ (NTAPI *PFN_WDF_DPC_ENQUEUE)(PWDF_DRIVER_GLOBALS, PVOID);
typedef void (NTAPI *PFN_WDF_DEVICE_FILE_CREATE)(PVOID Device, PVOID Request, PVOID FileObject);
typedef void (NTAPI *PFN_WDF_FILE_CLOSE)(PVOID FileObject);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_INIT_SET_FILE_OBJECT_CONFIG)(PWDF_DRIVER_GLOBALS, PWDFDEVICE_INIT, const void *, PVOID);

typedef NTSTATUS (NTAPI *PFN_WDF_DRIVER_DEVICE_ADD)(WDFDRIVER, PWDFDEVICE_INIT);
typedef NTSTATUS (NTAPI *PFN_WDF_DEVICE_PREPARE_HARDWARE)(WDFDEVICE, PCM_PARTIAL_RESOURCE_LIST, PCM_PARTIAL_RESOURCE_LIST);
typedef void (NTAPI *PFN_WDF_IO_QUEUE_IO_DEVICE_CONTROL)(WDFQUEUE, WDFREQUEST, ULONG_PTR, ULONG_PTR, ULONG);

/* Canonical KMDF 1.15 table indexes (wdffuncenum.h). */
#define IDX_WDF_DEVICE_CREATE 75
#define IDX_WDF_DEVICE_CREATE_SYMBOLIC_LINK 80
#define IDX_WDF_DRIVER_CREATE 116
#define IDX_WDF_IO_QUEUE_CREATE 152
#define IDX_WDF_REQUEST_COMPLETE 263
#define IDX_WDF_REQUEST_COMPLETE_WITH_INFORMATION 265
#define IDX_WDF_REQUEST_RETRIEVE_INPUT_BUFFER 269
#define IDX_WDF_DEVICE_INIT_SET_PNP_POWER_CALLBACKS 55
#define IDX_WDF_CM_RESOURCE_LIST_GET_COUNT 304
#define IDX_WDF_CM_RESOURCE_LIST_GET_DESCRIPTOR 305
#define IDX_WDF_DEVICE_INIT_ASSIGN_NAME 67
#define IDX_WDF_IO_QUEUE_GET_DEVICE 157
#define IDX_WDF_OBJECT_GET_TYPED_CONTEXT 202
#define IDX_WDF_OBJECT_ALLOCATE_CONTEXT 203
#define IDX_WDF_REQUEST_GET_IO_QUEUE 282
#define IDX_WDF_SPINLOCK_CREATE 315
#define IDX_WDF_SPINLOCK_ACQUIRE 316
#define IDX_WDF_SPINLOCK_RELEASE 317
#define IDX_WDF_TIMER_CREATE 318
#define IDX_WDF_TIMER_START 319
#define IDX_WDF_TIMER_STOP 320
#define IDX_WDF_DPC_CREATE 111
#define IDX_WDF_DPC_ENQUEUE 112
#define IDX_WDF_DEVICE_INIT_SET_FILE_OBJECT_CONFIG 71

typedef struct _WDF_BIND_INFO {
  ULONG Size;            /* 0 */
  PVOID Component;       /* 8 */
  ULONG Major;           /* 16 */
  ULONG Minor;           /* 20 */
  ULONG Build;           /* 24 */
  ULONG FuncCount;       /* 28 */
  PVOID *FuncTable;      /* 40 */
  PVOID Module;          /* 48 */
} WDF_BIND_INFO;

typedef struct _WDF_DRIVER_CONFIG {
  ULONG Size;                          /* 0 */
  PFN_WDF_DRIVER_DEVICE_ADD EvtDriverDeviceAdd;   /* 8 */
  PVOID EvtDriverUnload;               /* 16 */
  ULONG DriverInitFlags;               /* 24 */
} WDF_DRIVER_CONFIG;

/* First fields of WDF_PNPPOWER_EVENT_CALLBACKS (wdfdevice.h). */
typedef struct _WDF_PNPPOWER_EVENT_CALLBACKS {
  ULONG Size;                                  /* 0 */
  PVOID EvtDeviceD0Entry;                      /* 8 */
  PVOID EvtDeviceD0EntryPostInterruptsEnabled; /* 16 */
  PVOID EvtDeviceD0Exit;                       /* 24 */
  PVOID EvtDeviceD0ExitPreInterruptsDisabled;  /* 32 */
  PFN_WDF_DEVICE_PREPARE_HARDWARE EvtDevicePrepareHardware; /* 40 */
  PVOID EvtDeviceReleaseHardware;              /* 48 */
  PVOID _rest[10];
} WDF_PNPPOWER_EVENT_CALLBACKS;

typedef struct _WDF_IO_QUEUE_CONFIG {
  ULONG Size;                          /* 0 */
  ULONG DispatchType;                  /* 4 */
  ULONG PowerManaged;                  /* 8 */
  UCHAR AllowZeroLengthRequests;       /* 12 */
  UCHAR DefaultQueue;                  /* 13 */
  UCHAR _pad[2];
  PVOID EvtIoDefault;                  /* 16 */
  PVOID EvtIoRead;                     /* 24 */
  PVOID EvtIoWrite;                    /* 32 */
  PFN_WDF_IO_QUEUE_IO_DEVICE_CONTROL EvtIoDeviceControl; /* 40 */
  PVOID EvtIoInternalDeviceControl;    /* 48 */
  PVOID EvtIoStop;                     /* 56 */
  PVOID EvtIoResume;                   /* 64 */
  PVOID EvtIoCanceledOnQueue;          /* 72 */
  ULONG NumberOfPresentedRequests;     /* 80 */
  ULONG _pad2;
  WDFDRIVER Driver;                    /* 88 */
} WDF_IO_QUEUE_CONFIG;

/* WDF_OBJECT_ATTRIBUTES / WDF_OBJECT_CONTEXT_TYPE_INFO (wdfobject.h). */
typedef struct _MyCtx { ULONG magic; ULONG prep_done; } MyCtx;
typedef struct _WDF_OBJECT_CONTEXT_TYPE_INFO {
  ULONG Size; const char *ContextName; size_t ContextSize; const void *UniqueType; PVOID EvtDriverGetUniqueContextType;
} WDF_OBJECT_CONTEXT_TYPE_INFO;
typedef struct _WDF_OBJECT_ATTRIBUTES {
  ULONG Size; PVOID EvtCleanupCallback; PVOID EvtDestroyCallback;
  ULONG ExecutionLevel; ULONG SynchronizationScope; PVOID ParentObject;
  size_t ContextSizeOverride; const WDF_OBJECT_CONTEXT_TYPE_INFO *ContextTypeInfo;
} WDF_OBJECT_ATTRIBUTES;
_Static_assert(sizeof(WDF_OBJECT_CONTEXT_TYPE_INFO) == 40, "TypeInfo layout");
_Static_assert(sizeof(WDF_OBJECT_ATTRIBUTES) == 56, "Attributes layout");

static const WDF_OBJECT_CONTEXT_TYPE_INFO MyTypeInfo = {
  (ULONG)sizeof(WDF_OBJECT_CONTEXT_TYPE_INFO), "MY_DEVICE_CONTEXT", sizeof(MyCtx), NULL, NULL
};
static void NTAPI MyCleanup(PVOID object) { (void)object; }
static PVOID g_lock;

/* WDF_TIMER_CONFIG / WDF_DPC_CONFIG (wdftimer.h / wdfdpc.h). */
typedef struct _WDF_TIMER_CONFIG {
  ULONG Size; PFN_WDF_TIMER_FUNC EvtTimerFunc; ULONG Period;
  BOOLEAN_ AutomaticSerialization; UCHAR _pad[3]; ULONG TolerableDelay;
} WDF_TIMER_CONFIG;
typedef struct _WDF_DPC_CONFIG {
  ULONG Size; PFN_WDF_DPC_FUNC EvtDpcFunc; BOOLEAN_ AutomaticSerialization; UCHAR _pad[7];
} WDF_DPC_CONFIG;
_Static_assert(sizeof(WDF_TIMER_CONFIG) == 32, "TimerConfig layout");
_Static_assert(sizeof(WDF_DPC_CONFIG) == 24, "DpcConfig layout");

static volatile unsigned int *g_bar;
static PVOID g_timer;
static PVOID g_dpc;
static WDFDEVICE g_device;

/* WDF_FILEOBJECT_CONFIG (wdfdevice.h): EvtDeviceFileCreate@8, EvtFileClose@16,
   EvtFileCleanup@24, AutoForwardCleanupClose@32, FileObjectClass@36. */
typedef struct _WDF_FILEOBJECT_CONFIG {
  ULONG Size; PFN_WDF_DEVICE_FILE_CREATE EvtDeviceFileCreate;
  PFN_WDF_FILE_CLOSE EvtFileClose; PFN_WDF_FILE_CLOSE EvtFileCleanup;
  ULONG AutoForwardCleanupClose; ULONG FileObjectClass;
} WDF_FILEOBJECT_CONFIG;
_Static_assert(sizeof(WDF_FILEOBJECT_CONFIG) == 40, "FileObjectConfig layout");

typedef struct _MyFileCtx { ULONG magic; ULONG opens; } MyFileCtx;
static const WDF_OBJECT_CONTEXT_TYPE_INFO MyFileTypeInfo = {
  (ULONG)sizeof(WDF_OBJECT_CONTEXT_TYPE_INFO), "MY_FILE_CONTEXT", sizeof(MyFileCtx), NULL, NULL
};

static void NTAPI MyEvtTimer(PVOID Timer) {
  (void)Timer;
  if (g_bar) g_bar[3]++;
}
static void NTAPI MyDpcFunc(PVOID Dpc, PVOID Argument) {
  (void)Dpc; (void)Argument;
  if (g_bar) g_bar[4]++;
}

__declspec(dllimport) NTSTATUS NTAPI WdfVersionBind(PDRIVER_OBJECT, PUNICODE_STRING, WDF_BIND_INFO *, PWDF_DRIVER_GLOBALS *);
__declspec(dllimport) PVOID NTAPI MmMapIoSpace(ULONG_PTR, ULONG_PTR, ULONG);

static PVOID *WdfFunctions;
static PWDF_DRIVER_GLOBALS WdfDriverGlobals;

#define WDF_CALL(idx, type, ...) (((type)WdfFunctions[idx])(WdfDriverGlobals, __VA_ARGS__))

static NTSTATUS NTAPI MyPrepareHardware(WDFDEVICE Device, PCM_PARTIAL_RESOURCE_LIST Resources, PCM_PARTIAL_RESOURCE_LIST ResourcesTranslated)
{
  ULONG count;
  void *desc;
  unsigned long long start;
  unsigned int len;
  volatile unsigned int *bar;
  (void)Device; (void)Resources;
  count = WDF_CALL(IDX_WDF_CM_RESOURCE_LIST_GET_COUNT, PFN_WDF_CM_RESOURCE_LIST_GET_COUNT, ResourcesTranslated);
  if (count == 0) return (NTSTATUS)0xC0000034L; /* STATUS_OBJECT_NAME_NOT_FOUND */
  desc = WDF_CALL(IDX_WDF_CM_RESOURCE_LIST_GET_DESCRIPTOR, PFN_WDF_CM_RESOURCE_LIST_GET_DESCRIPTOR, ResourcesTranslated, 0);
  if (desc == NULL) return (NTSTATUS)0xC0000001L;
  /* CM_PARTIAL_RESOURCE_DESCRIPTOR (wdm.h): Type@0, Memory.Start@8, Length@16. */
  if (*(unsigned char *)desc != 3) return (NTSTATUS)0xC0000001L; /* CmResourceTypeMemory */
  start = *(unsigned long long *)((char *)desc + 8);
  len = *(unsigned int *)((char *)desc + 16);
  bar = (volatile unsigned int *)MmMapIoSpace((ULONG_PTR)start, len, 0);
  if (bar == NULL) return (NTSTATUS)0xC0000001L;
  if (bar[0] != 0x4C4F4F53u) return (NTSTATUS)0xC0000001L; /* "LOOS" magic */
  bar[1] = 0x1234;
  g_bar = bar;
  return 0;
}

static void NTAPI MyFileCreate(PVOID Device, PVOID Request, PVOID FileObject) {
  WDF_OBJECT_ATTRIBUTES fattrs = {0};
  MyFileCtx *fctx;
  (void)Device;
  fattrs.Size = (ULONG)sizeof(fattrs);
  fattrs.ContextTypeInfo = &MyFileTypeInfo;
  if (WDF_CALL(IDX_WDF_OBJECT_ALLOCATE_CONTEXT, PFN_WDF_OBJECT_ALLOCATE_CONTEXT, FileObject, &fattrs, (PVOID *)&fctx) == 0) {
    fctx->magic = 0xF11E0001;
    fctx->opens++;
  }
  WDF_CALL(IDX_WDF_REQUEST_COMPLETE, PFN_WDF_REQUEST_COMPLETE, Request, 0);
}
static void NTAPI MyFileCleanup(PVOID FileObject) {
  MyFileCtx *ctx = WDF_CALL(IDX_WDF_OBJECT_GET_TYPED_CONTEXT, PFN_WDF_OBJECT_GET_TYPED_CONTEXT_WORKER, FileObject, &MyFileTypeInfo);
  if (ctx && g_bar && ctx->magic == 0xF11E0001) g_bar[5] = ctx->opens;
}
static void NTAPI MyFileClose(PVOID FileObject) {
  (void)FileObject;
  if (g_bar) g_bar[6]++;
}

static void NTAPI MyEvtIoDeviceControl(WDFQUEUE Queue, WDFREQUEST Request, ULONG_PTR OutputLength, ULONG_PTR InputLength, ULONG Ioctl)
{
  unsigned char *buf;
  size_t len, i;
  NTSTATUS st;
  /* Also validates host->guest delivery of args 3/4 (lengths) and 5 (code),
     plus the request->queue->device->typed-context round-trip. */
  {
    WDFQUEUE q2 = WDF_CALL(IDX_WDF_REQUEST_GET_IO_QUEUE, PFN_WDF_REQUEST_GET_IO_QUEUE, Request);
    WDFDEVICE dev2 = WDF_CALL(IDX_WDF_IO_QUEUE_GET_DEVICE, PFN_WDF_IO_QUEUE_GET_DEVICE, Queue);
    MyCtx *ctx = WDF_CALL(IDX_WDF_OBJECT_GET_TYPED_CONTEXT, PFN_WDF_OBJECT_GET_TYPED_CONTEXT_WORKER, dev2, &MyTypeInfo);
    if (q2 != Queue || !ctx || ctx->magic != 0xCAFE1234) {
      WDF_CALL(IDX_WDF_REQUEST_COMPLETE, PFN_WDF_REQUEST_COMPLETE, Request, (NTSTATUS)0xC000000DL);
      return;
    }
    WDF_CALL(IDX_WDF_SPINLOCK_ACQUIRE, PFN_WDF_SPINLOCK_ACQUIRE, g_lock);
    ctx->prep_done++;
    WDF_CALL(IDX_WDF_SPINLOCK_RELEASE, PFN_WDF_SPINLOCK_RELEASE, g_lock);
  }
  if (Ioctl == 0x222004) {
    /* Queue the DPC; it runs later (host run_dpcs drives deferred work). */
    WDF_CALL(IDX_WDF_DPC_ENQUEUE, PFN_WDF_DPC_ENQUEUE, g_dpc);
    WDF_CALL(IDX_WDF_REQUEST_COMPLETE_WITH_INFORMATION, PFN_WDF_REQUEST_COMPLETE_WITH_INFORMATION, Request, 0, (ULONG_PTR)0);
    return;
  }
  if (Ioctl != 0x222000 || InputLength < 1 || OutputLength < 1) {
    WDF_CALL(IDX_WDF_REQUEST_COMPLETE, PFN_WDF_REQUEST_COMPLETE, Request, (NTSTATUS)0xC000000DL);
    return;
  }
  st = WDF_CALL(IDX_WDF_REQUEST_RETRIEVE_INPUT_BUFFER, PFN_WDF_REQUEST_RETRIEVE_INPUT_BUFFER, Request, 1, (PVOID *)&buf, &len);
  if (st != 0) {
    WDF_CALL(IDX_WDF_REQUEST_COMPLETE, PFN_WDF_REQUEST_COMPLETE, Request, st);
    return;
  }
  for (i = 0; i < len; i++) buf[i]++;
  WDF_CALL(IDX_WDF_REQUEST_COMPLETE_WITH_INFORMATION, PFN_WDF_REQUEST_COMPLETE_WITH_INFORMATION, Request, 0, (ULONG_PTR)len);
}

static const wchar_t link_name[] = L"\\DosDevices\\LoosKmdf";
static const wchar_t dev_name[] = L"\\Device\\LoosKmdf";

static NTSTATUS NTAPI MyDeviceAdd(WDFDRIVER Driver, PWDFDEVICE_INIT DeviceInit)
{
  WDF_PNPPOWER_EVENT_CALLBACKS pnp;
  WDF_IO_QUEUE_CONFIG qcfg;
  UNICODE_STRING link;
  WDFDEVICE device;
  WDFQUEUE queue;
  NTSTATUS st;
  (void)Driver;

  pnp = (WDF_PNPPOWER_EVENT_CALLBACKS){0};
  pnp.Size = (ULONG)sizeof(pnp);
  pnp.EvtDevicePrepareHardware = MyPrepareHardware;
  st = WDF_CALL(IDX_WDF_DEVICE_INIT_SET_PNP_POWER_CALLBACKS, PFN_WDF_DEVICE_INIT_SET_PNP_POWER_CALLBACKS, DeviceInit, &pnp);
  if (st != 0) return st;

  {
    UNICODE_STRING dn;
    dn.Length = (USHORT)((sizeof(dev_name) / sizeof(wchar_t) - 1) * 2);
    dn.MaximumLength = (USHORT)(sizeof(dev_name));
    dn.Buffer = dev_name;
    st = WDF_CALL(IDX_WDF_DEVICE_INIT_ASSIGN_NAME, PFN_WDF_DEVICE_INIT_ASSIGN_NAME, DeviceInit, &dn);
    if (st != 0) return st;
  }
  {
    WDF_FILEOBJECT_CONFIG fcfg = {0};
    fcfg.Size = (ULONG)sizeof(fcfg);
    fcfg.EvtDeviceFileCreate = MyFileCreate;
    fcfg.EvtFileClose = MyFileClose;
    fcfg.EvtFileCleanup = MyFileCleanup;
    st = WDF_CALL(IDX_WDF_DEVICE_INIT_SET_FILE_OBJECT_CONFIG, PFN_WDF_DEVICE_INIT_SET_FILE_OBJECT_CONFIG, DeviceInit, &fcfg, NULL);
    if (st != 0) return st;
  }

  st = WDF_CALL(IDX_WDF_DEVICE_CREATE, PFN_WDF_DEVICE_CREATE, DeviceInit, NULL, &device);
  if (st != 0) return st;

  {
    WDF_OBJECT_ATTRIBUTES cattrs = {0};
    MyCtx *ctx;
    cattrs.Size = (ULONG)sizeof(cattrs);
    cattrs.EvtCleanupCallback = (PVOID)MyCleanup;
    cattrs.ContextTypeInfo = &MyTypeInfo;
    st = WDF_CALL(IDX_WDF_SPINLOCK_CREATE, PFN_WDF_SPINLOCK_CREATE, NULL, &g_lock);
    if (st != 0) return st;
    st = WDF_CALL(IDX_WDF_OBJECT_ALLOCATE_CONTEXT, PFN_WDF_OBJECT_ALLOCATE_CONTEXT, device, &cattrs, (PVOID *)&ctx);
    if (st != 0) return st;
    WDF_CALL(IDX_WDF_SPINLOCK_ACQUIRE, PFN_WDF_SPINLOCK_ACQUIRE, g_lock);
    ctx->magic = 0xCAFE1234;
    WDF_CALL(IDX_WDF_SPINLOCK_RELEASE, PFN_WDF_SPINLOCK_RELEASE, g_lock);
  }
  g_device = device;

  {
    WDF_TIMER_CONFIG tcfg = {0};
    WDF_DPC_CONFIG dcfg = {0};
    tcfg.Size = (ULONG)sizeof(tcfg);
    tcfg.EvtTimerFunc = MyEvtTimer;
    tcfg.Period = 50; /* ms: periodic, re-armed by the framework */
    st = WDF_CALL(IDX_WDF_TIMER_CREATE, PFN_WDF_TIMER_CREATE, &tcfg, NULL, &g_timer);
    if (st != 0) return st;
    WDF_CALL(IDX_WDF_TIMER_START, PFN_WDF_TIMER_START, g_timer, (long long)50 * 10000);
    dcfg.Size = (ULONG)sizeof(dcfg);
    dcfg.EvtDpcFunc = MyDpcFunc;
    st = WDF_CALL(IDX_WDF_DPC_CREATE, PFN_WDF_DPC_CREATE, &dcfg, NULL, &g_dpc);
    if (st != 0) return st;
  }

  link.Length = (USHORT)((sizeof(link_name) / sizeof(wchar_t) - 1) * 2);
  link.MaximumLength = (USHORT)(sizeof(link_name));
  link.Buffer = link_name;
  st = WDF_CALL(IDX_WDF_DEVICE_CREATE_SYMBOLIC_LINK, PFN_WDF_DEVICE_CREATE_SYMBOLIC_LINK, device, &link);
  if (st != 0) return st;

  qcfg = (WDF_IO_QUEUE_CONFIG){0};
  qcfg.Size = (ULONG)sizeof(qcfg);
  qcfg.DispatchType = 0;   /* WdfIoQueueDispatchSequential */
  qcfg.PowerManaged = 2;   /* WdfUseDefault */
  qcfg.DefaultQueue = 1;
  qcfg.EvtIoDeviceControl = MyEvtIoDeviceControl;
  return WDF_CALL(IDX_WDF_IO_QUEUE_CREATE, PFN_WDF_IO_QUEUE_CREATE, device, &qcfg, NULL, &queue);
}

NTSTATUS DriverEntry(PDRIVER_OBJECT DriverObject, PUNICODE_STRING RegistryPath)
{
  WDF_BIND_INFO bind;
  WDF_DRIVER_CONFIG config;
  WDFDRIVER driver;
  NTSTATUS st;

  bind = (WDF_BIND_INFO){0};
  bind.Size = (ULONG)sizeof(bind);
  bind.Major = 1;
  bind.Minor = 15;
  bind.Build = 0;
  st = WdfVersionBind(DriverObject, RegistryPath, &bind, &WdfDriverGlobals);
  if (st != 0) return st;
  WdfFunctions = bind.FuncTable;

  config = (WDF_DRIVER_CONFIG){0};
  config.Size = (ULONG)sizeof(config);
  config.EvtDriverDeviceAdd = MyDeviceAdd;
  return WDF_CALL(IDX_WDF_DRIVER_CREATE, PFN_WDF_DRIVER_CREATE, DriverObject, RegistryPath, NULL, &config, &driver);
}
