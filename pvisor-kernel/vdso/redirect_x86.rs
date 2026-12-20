// SPDX-License-Identifier: MPL-2.0
//! Stackless Ring 3 continuations, assembled separately from the kernel.

#![no_std]

core::arch::global_asm!(
    r#"
    .section .text.redirect,"ax",@progbits
    .Lstart:
    // RAX = byte-swapped offset:16 | continuation:48. Read one full-width ID
    // from the read-only page immediately below the vDSO. Preserve flags.
    mov rcx, rax
    bswap rcx
    movzx eax, cx
    mov cx, 0
    bswap rcx
    lea r11, [rip + .Lstart - 0x1f30]
    mov eax, dword ptr [r11 + rax]
    notrack jmp rcx

    .org 40
    // time(NULL): RDI is known zero. No call, red-zone use or syscall fallback.
    mov rcx, rax
    mov rdi, rdx
    .Lretry:
    mov eax, dword ptr [rip + .Lstart - 0x4f30 + 0x80]
    test al, 1
    jnz .Lretry
    shl rax, 32
    or r11, rax
    lfence
    rdtsc
    shl rdx, 32
    or rax, rdx
    sub rax, qword ptr [rip + .Lstart - 0x4f30 + 0x88]
    jb .Lagain
    // Include the fractional boot epoch, which is absent from VVAR basetime.
    mul qword ptr [rip + .Lstart - 0x4f30 + 0x300]
    add rax, qword ptr [rip + .Lstart - 0x4f30 + 0xa8]
    adc rdx, 0
    add rax, qword ptr [rip + .Lstart - 0x4f30 + 0x310]
    adc rdx, 0
    div qword ptr [rip + .Lstart - 0x4f30 + 0x308]
    add rax, qword ptr [rip + .Lstart - 0x4f30 + 0xa0]
    ror r11, 32
    cmp r11d, dword ptr [rip + .Lstart - 0x4f30 + 0x80]
    jne .Lchanged
    shr r11, 32
    // Restore OF, then SF/ZF/AF/PF/CF from the original SYSCALL flags.
    mov rdx, rax
    mov eax, r11d
    mov ah, al
    mov al, 127
    bt r11d, 11
    adc al, 0
    sahf
    mov rax, rdx
    mov rdx, rdi
    mov edi, 0
    notrack jmp rcx
    .Lchanged:
    ror r11, 32
    .Lagain:
    mov r11d, r11d
    jmp .Lretry
"#
);
