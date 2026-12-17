/*
 * Minimal real WDM PnP driver fixture for loos-syshost tests.
 * Built with MinGW-w64 (-nostdlib, subsystem native) against libntoskrnl.a;
 * structs are declared here at their real Windows x64 offsets (the mingw
 * wdm.h DRIVER_OBJECT layout differs from real Windows, so this file does
 * not include it). Regenerate with tools/build_driver_fixtures.sh.
 *
 * DriverEntry registers DriverExtension->AddDevice; the host's PnP manager
 * (NtHost::pnp_add_device) calls it with a fake PDO; AddDevice creates the
 * FDO, attaches, links \DosDevices\LoosWdm, and the IOCTL dispatch echoes
 * by incrementing the first two buffer bytes.
 */
#include <stddef.h>
typedef void *PVOID;
typedef long NTSTATUS;
typedef unsigned short USHORT;
typedef unsigned char UCHAR;
typedef unsigned int ULONG;
typedef unsigned long long ULONG_PTR; /* LLP64: ULONG_PTR is 8 bytes on x64 Windows */
typedef unsigned short WCHAR;
typedef WCHAR *PWSTR;
#define NTAPI __attribute__((ms_abi))
typedef struct _UNICODE_STRING { USHORT Length; USHORT MaximumLength; PWSTR Buffer; } UNICODE_STRING, *PUNICODE_STRING;
typedef struct _DRIVER_OBJECT DRIVER_OBJECT, *PDRIVER_OBJECT;
typedef struct _DEVICE_OBJECT DEVICE_OBJECT, *PDEVICE_OBJECT;
typedef NTSTATUS (NTAPI *PDRIVER_ADD_DEVICE)(PDRIVER_OBJECT, PDEVICE_OBJECT);
typedef struct _DRIVER_EXTENSION { PDRIVER_OBJECT DriverObject; PDRIVER_ADD_DEVICE AddDevice; ULONG Count; ULONG _pad; UNICODE_STRING ServiceKeyName; } DRIVER_EXTENSION, *PDRIVER_EXTENSION;
struct _DRIVER_OBJECT {
  USHORT Type; USHORT Size; ULONG _pad0;
  PDEVICE_OBJECT DeviceObject; ULONG Flags; ULONG _pad1;
  PVOID DriverStart; ULONG DriverSize; ULONG _pad2;
  PVOID DriverSection; PDRIVER_EXTENSION DriverExtension;
  PVOID MajorFunction[28]; PVOID DriverUnload;
};
struct _DEVICE_OBJECT {
  USHORT Type; USHORT Size; ULONG ReferenceCount;
  PDRIVER_OBJECT DriverObject; PDEVICE_OBJECT NextDevice; PDEVICE_OBJECT AttachedDevice;
  PVOID CurrentIrp; PVOID Timer; ULONG Flags; ULONG Characteristics; PVOID Vpb;
  PVOID DeviceExtension; ULONG DeviceType; UCHAR StackSize; UCHAR _tail[248];
};
typedef struct _IO_STACK_LOCATION {
  UCHAR MajorFunction; UCHAR MinorFunction; UCHAR Flags; UCHAR Control; ULONG _pad0;
  ULONG_PTR OutputBufferLength; ULONG_PTR InputBufferLength; ULONG IoControlCode; ULONG _pad1;
  PVOID Type3InputBuffer; UCHAR _pad2[8]; PVOID FileObject; PVOID CompletionRoutine; PVOID Context;
} IO_STACK_LOCATION, *PIO_STACK_LOCATION;
typedef struct _IRP {
  UCHAR _pad0[24]; PVOID SystemBuffer; UCHAR _pad1[16];
  NTSTATUS IoStatusStatus; ULONG _pad2; ULONG_PTR IoStatusInformation;
  UCHAR _pad3[184 - 64]; PVOID CurrentStackLocation;
} IRP, *PIRP;

__declspec(dllimport) NTSTATUS NTAPI IoCreateDevice(PDRIVER_OBJECT, ULONG, PUNICODE_STRING, ULONG, ULONG, UCHAR, PDEVICE_OBJECT *);
__declspec(dllimport) NTSTATUS NTAPI IoCreateSymbolicLink(PUNICODE_STRING, PUNICODE_STRING);
__declspec(dllimport) PDEVICE_OBJECT NTAPI IoAttachDeviceToDeviceStack(PDEVICE_OBJECT, PDEVICE_OBJECT);
__declspec(dllimport) void NTAPI IofCompleteRequest(PIRP, UCHAR);
__declspec(dllimport) PVOID NTAPI ExAllocatePoolWithTag(ULONG, ULONG_PTR, ULONG);
__declspec(dllimport) PVOID NTAPI MmMapIoSpace(ULONG_PTR, ULONG_PTR, ULONG);
__declspec(dllimport) NTSTATUS NTAPI IoConnectInterrupt(PVOID *, PVOID, PVOID, PVOID, ULONG, UCHAR, UCHAR, ULONG, UCHAR, ULONG_PTR, UCHAR);
__declspec(dllimport) void NTAPI IoDisconnectInterrupt(PVOID);
__declspec(dllimport) void NTAPI IoDetachDevice(PDEVICE_OBJECT, PDEVICE_OBJECT);
__declspec(dllimport) void NTAPI IoDeleteDevice(PDEVICE_OBJECT);
typedef long long LARGE_INTEGER;
typedef LARGE_INTEGER *PLARGE_INTEGER;
typedef long LONG;
__declspec(dllimport) void NTAPI KeInitializeEvent(PVOID, ULONG, UCHAR);
__declspec(dllimport) LONG NTAPI KeSetEvent(PVOID, LONG, UCHAR);
__declspec(dllimport) NTSTATUS NTAPI KeWaitForSingleObject(PVOID, ULONG, UCHAR, PLARGE_INTEGER);
__declspec(dllimport) void NTAPI KeInitializeTimer(PVOID);
__declspec(dllimport) UCHAR NTAPI KeSetTimerEx(PVOID, PLARGE_INTEGER, ULONG, PVOID);
__declspec(dllimport) void NTAPI KeInitializeDpc(PVOID, PVOID, PVOID);
typedef struct _OBJECT_ATTRIBUTES {
  ULONG Length; PVOID RootDirectory; PUNICODE_STRING ObjectName;
  ULONG Attributes; PVOID SecurityDescriptor; PVOID SecurityQualityOfService;
} OBJECT_ATTRIBUTES, *POBJECT_ATTRIBUTES;
__declspec(dllimport) NTSTATUS NTAPI ZwCreateKey(PVOID *, ULONG, POBJECT_ATTRIBUTES, ULONG, PVOID, ULONG, PVOID);
__declspec(dllimport) NTSTATUS NTAPI ZwSetValueKey(PVOID, PUNICODE_STRING, ULONG, ULONG, PVOID, ULONG);
__declspec(dllimport) NTSTATUS NTAPI ZwQueryValueKey(PVOID, PUNICODE_STRING, ULONG, PVOID, ULONG, PVOID);
__declspec(dllimport) NTSTATUS NTAPI ZwClose(PVOID);
typedef struct _IO_STATUS_BLOCK { NTSTATUS Status; ULONG_PTR Information; } IO_STATUS_BLOCK;
__declspec(dllimport) NTSTATUS NTAPI ZwCreateFile(PVOID *, ULONG, POBJECT_ATTRIBUTES, IO_STATUS_BLOCK *, PLARGE_INTEGER, ULONG, ULONG, ULONG, ULONG, PVOID, ULONG);
__declspec(dllimport) NTSTATUS NTAPI ZwReadFile(PVOID, PVOID, PVOID, PVOID, IO_STATUS_BLOCK *, PVOID, ULONG, PLARGE_INTEGER, PVOID);

static volatile unsigned int *bar_reg;
static PVOID int_obj;

static UCHAR NTAPI loos_isr(PVOID intr, PVOID ctx) {
  (void)intr; (void)ctx;
  if (bar_reg) bar_reg[1]++;
  return 1; /* TRUE: handled */
}

/* Sync objects (opaque storage; the kernel APIs manage the contents). */
static unsigned char g_event[48];
static unsigned char g_timer[64];
static unsigned char g_dpc[64];

static void NTAPI loos_dpc(PVOID dpc, PVOID ctx, PVOID a1, PVOID a2) {
  (void)dpc; (void)ctx; (void)a1; (void)a2;
  if (bar_reg) bar_reg[2]++;
  KeSetEvent(g_event, 0, 0);
}

static WCHAR devname[] = L"\\Device\\LoosWdm";
static WCHAR linkname[] = L"\\DosDevices\\LoosWdm";
static UNICODE_STRING dev_us = { sizeof(devname) - 2, sizeof(devname), devname };
static UNICODE_STRING link_us = { sizeof(linkname) - 2, sizeof(linkname), linkname };
static WCHAR regkeyname[] = L"\\Registry\\Machine\\SYSTEM\\CurrentControlSet\\Services\\LoosWdm";
static WCHAR pollname[] = L"PollMs";
static WCHAR startedname[] = L"Started";
static UNICODE_STRING regkey_us = { sizeof(regkeyname) - 2, sizeof(regkeyname), regkeyname };
static UNICODE_STRING poll_us = { sizeof(pollname) - 2, sizeof(pollname), pollname };
static UNICODE_STRING started_us = { sizeof(startedname) - 2, sizeof(startedname), startedname };
static WCHAR cfgname[] = L"\\LoOS\\config.txt";
static UNICODE_STRING cfg_us = { sizeof(cfgname) - 2, sizeof(cfgname), cfgname };
static PDEVICE_OBJECT g_fdo;
static PDEVICE_OBJECT g_pdo;

static NTSTATUS NTAPI complete(PIRP irp, NTSTATUS status, ULONG_PTR info) {
  irp->IoStatusStatus = status;
  irp->IoStatusInformation = info;
  IofCompleteRequest(irp, 0);
  return status;
}

static NTSTATUS NTAPI dispatch(PDEVICE_OBJECT dev, PIRP irp) {
  PIO_STACK_LOCATION stack = (PIO_STACK_LOCATION)irp->CurrentStackLocation;
  if (stack->MajorFunction == 0) {
    /* IRP_MJ_CREATE: claim an FsContext marker the host can read back. */
    unsigned char *fo = (unsigned char *)stack->FileObject;
    if (fo) {
      *(unsigned int *)(fo + 24) = 0xCF57;
      if (bar_reg) bar_reg[7] = *(unsigned int *)(fo + 24);
    }
    return complete(irp, 0, 0);
  }
  if (stack->MajorFunction == 27) {
    if (stack->MinorFunction == 2) {
      /* IRP_MN_REMOVE_DEVICE: tear down in reverse order of AddDevice. */
      if (int_obj) IoDisconnectInterrupt(int_obj);
      IoDetachDevice(dev, g_pdo);
      IoDeleteDevice(dev);
      return complete(irp, 0, 0);
    }
    /* IRP_MJ_PNP START_DEVICE: walk the translated resource list at Parameters+16. */
    char *res = *(char **)((char *)stack + 16);
    unsigned int count = *(unsigned int *)(res + 4);
    unsigned int i;
    NTSTATUS st = (NTSTATUS)0xC0000001L;
    if (stack->MinorFunction == 0) {
      for (i = 0; i < count; i++) {
        char *d = res + 8 + i * 24;
        if (d[0] == 3) { /* CmResourceTypeMemory */
          bar_reg = (volatile unsigned int *)MmMapIoSpace(*(ULONG_PTR *)(d + 8), *(unsigned int *)(d + 16), 0);
          if (bar_reg) st = 0;
        } else if (d[0] == 2) { /* CmResourceTypeInterrupt */
          unsigned int vector = *(unsigned int *)(d + 12);
          unsigned int level = *(unsigned int *)(d + 8);
          IoConnectInterrupt(&int_obj, (PVOID)loos_isr, NULL, NULL, vector, (UCHAR)level, (UCHAR)level, 0, 1, 0, 0);
        }
      }
      if (st == 0) {
        /* Periodic 50 ms timer: expiry queues the DPC, which stamps the
           BAR and signals the event a status IOCTL can wait on. */
        LARGE_INTEGER due = -50LL * 10000; /* relative -50 ms, 100 ns units */
        KeInitializeEvent(g_event, 0 /*NotificationEvent*/, 0);
        KeInitializeTimer(g_timer);
        KeInitializeDpc(g_dpc, (PVOID)loos_dpc, NULL);
        KeSetTimerEx(g_timer, &due, 50, g_dpc);
      }
      if (st == 0) {
        /* Service config from the registry: poll interval in, started flag out. */
        OBJECT_ATTRIBUTES oa = {0};
        PVOID hkey = NULL;
        oa.Length = sizeof(oa);
        oa.ObjectName = &regkey_us;
        if (ZwCreateKey(&hkey, 0, &oa, 0, NULL, 0, NULL) == 0 && hkey) {
          unsigned int started = 1;
          unsigned char buf[64];
          ULONG reslen = 0;
          ZwSetValueKey(hkey, &started_us, 0, 4 /*REG_DWORD*/, &started, 4);
          if (ZwQueryValueKey(hkey, &poll_us, 2 /*KeyValuePartialInformation*/, buf, sizeof(buf), &reslen) == 0 && bar_reg) {
            if (*(unsigned int *)(buf + 4) == 4 && *(unsigned int *)(buf + 12) >= 4)
              bar_reg[3] = *(unsigned int *)(buf + 16);
          }
          if (ZwQueryValueKey(hkey, &started_us, 2, buf, sizeof(buf), &reslen) == 0 && bar_reg) {
            bar_reg[4] = *(unsigned int *)(buf + 16);
          }
          ZwClose(hkey);
        }
      }
      if (st == 0) {
        /* Config file: ZwCreateFile + ZwReadFile, stamp BAR[5]=bytes, BAR[6]=first dword. */
        OBJECT_ATTRIBUTES oa = {0};
        IO_STATUS_BLOCK iosb;
        PVOID hfile = NULL;
        unsigned char fbuf[32];
        LARGE_INTEGER off = {0};
        oa.Length = sizeof(oa);
        oa.ObjectName = &cfg_us;
        if (ZwCreateFile(&hfile, 0x80000000UL /*GENERIC_READ*/, &oa, &iosb, NULL, 0x80, 7, 1 /*FILE_OPEN*/, 0, NULL, 0) == 0 && hfile) {
          if (ZwReadFile(hfile, NULL, NULL, NULL, &iosb, fbuf, sizeof(fbuf), &off, NULL) == 0 && bar_reg) {
            bar_reg[5] = (unsigned int)iosb.Information;
            if (iosb.Information >= 4) bar_reg[6] = *(unsigned int *)fbuf;
          }
          ZwClose(hfile);
        }
      }
    }
    return complete(irp, st, 0);
  }
  if (stack->MajorFunction == 14) {
    if (stack->IoControlCode == 0x222008) {
      unsigned int *buf = (unsigned int *)irp->SystemBuffer;
      buf[0] = (unsigned int)KeWaitForSingleObject(g_event, 1 /*Executive*/, 0, NULL);
      buf[1] = bar_reg ? bar_reg[2] : 0;
      return complete(irp, 0, 8);
    }
    if (stack->IoControlCode == 0x222004) {
      unsigned int *buf = (unsigned int *)irp->SystemBuffer;
      buf[0] = bar_reg ? bar_reg[1] : 0;
      return complete(irp, 0, 4);
    }
    if (stack->IoControlCode != 0x222000) return complete(irp, (NTSTATUS)0xC0000010L, 0);
    char *buf = (char *)irp->SystemBuffer;
    buf[0]++; buf[1]++;
    return complete(irp, 0, stack->InputBufferLength);
  }
  return complete(irp, 0, 0);
}

static NTSTATUS NTAPI add_device(PDRIVER_OBJECT drv, PDEVICE_OBJECT pdo) {
  NTSTATUS st;
  g_pdo = pdo;
  st = IoCreateDevice(drv, 0x40, &dev_us, 0x22, 0, 0, &g_fdo);
  if (st != 0) return st;
  g_fdo->DeviceExtension = ExAllocatePoolWithTag(0, 0x40, 0x4C6F4F53UL);
  IoAttachDeviceToDeviceStack(g_fdo, pdo);
  return IoCreateSymbolicLink(&link_us, &dev_us);
}

NTSTATUS NTAPI DriverEntry(PDRIVER_OBJECT drv, PUNICODE_STRING reg) {
  (void)reg;
  drv->DriverExtension->AddDevice = add_device;
  drv->MajorFunction[0] = dispatch;
  drv->MajorFunction[14] = dispatch;
  drv->MajorFunction[27] = dispatch;
  return 0;
}
