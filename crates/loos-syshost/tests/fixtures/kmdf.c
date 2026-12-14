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
  return 0;
}

static void NTAPI MyEvtIoDeviceControl(WDFQUEUE Queue, WDFREQUEST Request, ULONG_PTR OutputLength, ULONG_PTR InputLength, ULONG Ioctl)
{
  unsigned char *buf;
  size_t len, i;
  NTSTATUS st;
  (void)Queue;
  /* Also validates host->guest delivery of args 3/4 (lengths) and 5 (code). */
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

  st = WDF_CALL(IDX_WDF_DEVICE_CREATE, PFN_WDF_DEVICE_CREATE, DeviceInit, NULL, &device);
  if (st != 0) return st;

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
