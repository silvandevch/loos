/* What a bridge kernel carries (boot/build-bridge.sh, crates/kffi/src/conf.rs); empty in every other kernel. */
    .section .rodata.payload, "a"
    .balign 16
    .globl loos_payload, loos_payload_end
loos_payload:
#ifdef PAYLOAD
    .incbin PAYLOAD
#endif
loos_payload_end:
