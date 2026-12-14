/*
 * Real MinGW-built NDIS 5.1 miniport fixture for loos-syshost tests.
 * Regenerate with tools/build_driver_fixtures.sh.
 * Uses the legacy wrapper registration API with the real 5.1
 * characteristics layout (MajorVersion@0, handlers at the offsets in
 * the struct below). Send stamps 0xEE via NdisGetFirstBufferFromPacket.
 */
#include <stddef.h>
typedef void *PVOID;
typedef long NTSTATUS;
typedef unsigned int UINT;
typedef unsigned int NDIS_STATUS;
typedef PVOID NDIS_HANDLE, *PNDIS_HANDLE;
typedef unsigned int NDIS_MEDIUM;
typedef NDIS_STATUS *PNDIS_STATUS;
typedef NDIS_MEDIUM *PNDIS_MEDIUM;
typedef UINT *PUINT;
typedef struct _DRIVER_OBJECT *PDRIVER_OBJECT;
typedef struct _UNICODE_STRING { unsigned short Length; unsigned short MaximumLength; unsigned short *Buffer; } UNICODE_STRING, *PUNICODE_STRING;
typedef struct _NDIS_PACKET *PNDIS_PACKET;
typedef struct _NDIS_BUFFER *PNDIS_BUFFER;
#define NTAPI __attribute__((ms_abi))
#define NDIS_STATUS_SUCCESS ((NDIS_STATUS)0)

typedef NDIS_STATUS (NTAPI *W_INITIALIZE_HANDLER)(
    PNDIS_STATUS OpenErrorStatus,
    UINT *SelectedMediumIndex,
    PNDIS_MEDIUM MediumArray,
    UINT MediumArraySize,
    NDIS_HANDLE MiniportAdapterContext,
    NDIS_HANDLE WrapperConfigurationContext);
typedef void (NTAPI *W_HALT_HANDLER)(NDIS_HANDLE);
typedef NDIS_STATUS (NTAPI *W_SEND_HANDLER)(NDIS_HANDLE, PNDIS_PACKET, UINT);
typedef unsigned char BOOLEAN_;
typedef BOOLEAN_ (NTAPI *W_CHECK_FOR_HANG_HANDLER)(NDIS_HANDLE);

typedef struct _NDIS_MINIPORT_CHARACTERISTICS {
  unsigned char MajorNdisVersion;    /* 0 */
  unsigned char MinorNdisVersion;    /* 1 */
  unsigned int Reserved;             /* 4 */
  W_CHECK_FOR_HANG_HANDLER CheckForHangHandler;      /* 8 */
  void *DisableInterruptHandler;                     /* 16 */
  void *EnableInterruptHandler;                      /* 24 */
  W_HALT_HANDLER HaltHandler;                        /* 32 */
  void *HandleInterruptHandler;                      /* 40 */
  W_INITIALIZE_HANDLER InitializeHandler;            /* 48 */
  void *ISRHandler;                                  /* 56 */
  void *QueryInformationHandler;                     /* 64 */
  void *ReconfigureHandler;                          /* 72 */
  void *ResetHandler;                                /* 80 */
  W_SEND_HANDLER SendHandler;                        /* 88 */
  void *SetInformationHandler;                       /* 96 */
  void *TransferDataHandler;                         /* 104 */
  void *CancelSendPacketsHandler;                    /* 112 */
  void *PnPEventNotifyHandler;                       /* 120 */
  void *AdapterShutdownHandler;                      /* 128 */
  void *Reserved1; void *Reserved2; void *Reserved3; void *Reserved4;
} NDIS_MINIPORT_CHARACTERISTICS, *PNDIS_MINIPORT_CHARACTERISTICS;

__declspec(dllimport) void NTAPI NdisInitializeWrapper(PNDIS_HANDLE, PVOID, PVOID, PVOID);
__declspec(dllimport) NDIS_STATUS NTAPI NdisMRegisterMiniport(NDIS_HANDLE, PNDIS_MINIPORT_CHARACTERISTICS, UINT);
__declspec(dllimport) NDIS_STATUS NTAPI NdisGetFirstBufferFromPacket(PNDIS_PACKET, PNDIS_BUFFER *, PVOID *, PUINT, PUINT);
typedef unsigned long long ULONG_PTR;
__declspec(dllimport) void NTAPI RtlZeroMemory(PVOID, ULONG_PTR);

static NDIS_STATUS NTAPI MiniportInitialize(
    PNDIS_STATUS ErrorCode,
    UINT *SelectedMediumIndex,
    PNDIS_MEDIUM MediumArray,
    UINT MediumArraySize,
    NDIS_HANDLE MiniportAdapterContext,
    NDIS_HANDLE WrapperConfigurationContext)
{
    (void)MediumArray; (void)MediumArraySize; (void)MiniportAdapterContext; (void)WrapperConfigurationContext;
    *ErrorCode = NDIS_STATUS_SUCCESS;
    *SelectedMediumIndex = 0;
    return NDIS_STATUS_SUCCESS;
}

static void NTAPI MiniportHalt(NDIS_HANDLE MiniportAdapterContext)
{
    (void)MiniportAdapterContext;
}

static NDIS_STATUS NTAPI MiniportSend(
    NDIS_HANDLE MiniportAdapterContext,
    PNDIS_PACKET Packet,
    UINT Flags)
{
    PNDIS_BUFFER first;
    PVOID va;
    UINT len, total;
    (void)MiniportAdapterContext; (void)Flags;
    NdisGetFirstBufferFromPacket(Packet, &first, &va, &len, &total);
    if (va != NULL && len > 0) {
        ((char *)va)[0] = (char)0xEE;
    }
    return NDIS_STATUS_SUCCESS;
}

static BOOLEAN_ NTAPI MiniportCheckForHang(NDIS_HANDLE MiniportAdapterContext)
{
    (void)MiniportAdapterContext;
    return 0;
}

NDIS_STATUS DriverEntry(PDRIVER_OBJECT DriverObject, PUNICODE_STRING RegistryPath)
{
    NDIS_HANDLE wrapper;
    NDIS_MINIPORT_CHARACTERISTICS chars;
    (void)DriverObject; (void)RegistryPath;

    NdisInitializeWrapper(&wrapper, DriverObject, RegistryPath, NULL);
    if (wrapper == NULL) return (NDIS_STATUS)0xC0000001L;

    RtlZeroMemory(&chars, sizeof(chars));
    chars.MajorNdisVersion = 5;
    chars.MinorNdisVersion = 1;
    chars.InitializeHandler = MiniportInitialize;
    chars.HaltHandler = MiniportHalt;
    chars.SendHandler = MiniportSend;
    chars.CheckForHangHandler = MiniportCheckForHang;
    return NdisMRegisterMiniport(wrapper, &chars, sizeof(chars));
}
