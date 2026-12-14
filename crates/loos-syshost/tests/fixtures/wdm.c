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

static volatile unsigned int *bar_reg;
static PVOID int_obj;

static UCHAR NTAPI loos_isr(PVOID intr, PVOID ctx) {
  (void)intr; (void)ctx;
  if (bar_reg) bar_reg[1]++;
  return 1; /* TRUE: handled */
}

static WCHAR devname[] = L"\\Device\\LoosWdm";
static WCHAR linkname[] = L"\\DosDevices\\LoosWdm";
static UNICODE_STRING dev_us = { sizeof(devname) - 2, sizeof(devname), devname };
static UNICODE_STRING link_us = { sizeof(linkname) - 2, sizeof(linkname), linkname };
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
    }
    return complete(irp, st, 0);
  }
  if (stack->MajorFunction == 14) {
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
