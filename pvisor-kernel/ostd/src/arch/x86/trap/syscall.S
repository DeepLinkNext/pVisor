/* SPDX-License-Identifier: MPL-2.0 OR MIT
 *
 * The original source code is from [trapframe-rs](https://github.com/rcore-os/trapframe-rs),
 * which is released under the following license:
 *
 * SPDX-License-Identifier: MIT
 *
 * Copyright (c) 2020 - 2024 Runji Wang
 *
 * We make the following new changes:
 * * Skip saving/restoring the fsgsbase registers.
 * * Use new logic to determine whether to use sysret or iret.
 *
 * These changes are released under the following license:
 *
 * SPDX-License-Identifier: MPL-2.0
 */


.text
.code64

.global syscall_return
syscall_return: # (regs: &mut RawUserContext) -> u64
    # save callee-saved registers
    push r15
    push r14
    push r13
    push r12
    push rbp
    push rbx

    push rdi                # keep rsp 16 bytes align
    mov gs:4, rsp           # store kernel rsp -> TSS.sp0
    # Keep the stack copy for interrupts. SYSCALL can load the context
    # directly from the unused ring-2 stack slot, without chasing sp0.
    lea rax, [rdi + 19*8]
    mov gs:20, rax          # TSS.sp2 points just past trap_num
    lea rsp, [rdi + 16*8]   # saved RIP; also the IRET frame base

    # restore user gsbase
    swapgs

    # Load SYSRET inputs first, without walking RSP through the register file.
    mov rcx, [rsp - 14*8]
    mov r11, [rsp - 5*8]
    mov rax, [rsp - 16*8]
    mov rbx, [rsp - 15*8]
    mov rdx, [rsp - 13*8]
    mov rsi, [rsp - 12*8]
    mov rdi, [rsp - 11*8]
    mov rbp, [rsp - 10*8]
    mov r8,  [rsp - 8*8]
    mov r9,  [rsp - 7*8]
    mov r10, [rsp - 6*8]
    mov r12, [rsp - 4*8]
    mov r13, [rsp - 3*8]
    mov r14, [rsp - 2*8]
    mov r15, [rsp - 1*8]

    # Determine whether to use sysret or iret.
    # If returning to user space with a clean context,
    # the fast sysret path can be used;
    # otherwise, the slower iret path should be used.
    # Reference: <https://elixir.bootlin.com/linux/v6.0.9/source/arch/x86/entry/entry_64.S#L122>.

    cmp qword ptr [rsp], rcx      # sysret requires rcx = rip
    jne _syscall_iret

    cmp qword ptr [rsp + 8], r11  # sysret requires r11 = rflags
    jne _syscall_iret

    test r11, 0x10100             # sysret requires rflags not contain RF and TF flags
    jnz _syscall_iret

    shl rcx, 64 - {ADDRESS_WIDTH}
    sar rcx, 64 - {ADDRESS_WIDTH}
    cmp qword ptr [rsp], rcx      # sysret requires rip be a canonical address
    je _syscall_sysret
    mov rcx, [rsp]

_syscall_iret:
    # construct trap frame
    push {USER_SS}          # push ss
    push [rsp - 8*8]        # push rsp
    push [rsp + 3*8]        # push rflags
    push {USER_CS}          # push cs
    push [rsp + 4*8]        # push rip

    iretq

_syscall_sysret:
    mov rsp, [rsp - 9*8]    # load rsp

    # sysretq instruction do:
    # - load cs, ss
    # - load rflags <- r11
    # - load rip <- rcx
    sysretq

.p2align 5
.global gateway_entry
gateway_entry:
    # syscall instruction do:
    # - load cs
    # - store rflags -> r11
    # - mask rflags
    # - store rip -> rcx
    # - load rip

    swapgs                  # swap in kernel gs
    mov gs:12, rsp          # store user rsp -> scratch at TSS.sp1
    mov rsp, gs:20          # rsp -> error code of UserContext

    # Gateway follows error_code. Never touch user memory or build a frame.
    cmp qword ptr [rsp + {SELECTORS}], 0
    je .Lfull
    cmp rax, 255
    ja .Lfull
    # A full entry overwrites these scratch slots. Keep the selector in
    # R8 across both RDTSCs, independent of the timestamp dependency chain.
    mov [rsp - 4*8], rax
    mov [rsp - 3*8], rdx
    mov [rsp - 2*8], r8
    movzx r8d, al
    cmp qword ptr [rsp + {VERSION_PTR}], 0
    je .Lcheck
    rdtsc
    shl rdx, 32
    or rax, rdx
    mov [rsp - 8], rax
.Lcheck:
    mov rdx, [rsp + {SELECTORS}]
    movzx r8d, byte ptr [rdx + r8]
    cmp r8d, 6
    ja .Lmiss
    test r8d, r8d
    jz .Lcheck_null
    cmp qword ptr [rsp + {WORD_TARGET}], 0
    je .Lmiss
.Lresume:
    test r11, 0x10100
    jnz .Lmiss
    cmp rcx, 0x10000
    jb .Lmiss
    movabs rdx, {USER_END}
    cmp rcx, rdx
    jae .Lmiss
    sub qword ptr [rsp + {REMAINING}], 1
    jb .Lmiss
    cmp qword ptr [rsp + {VERSION_PTR}], 0
    je .Lredirect

    # A changed steal version invalidates only this interval.
    rdtsc
    shl rdx, 32
    or rax, rdx
    sub rax, [rsp - 8]
    mov rdx, [rsp + {VERSION_PTR}]
    mov edx, [rdx]
    cmp edx, [rsp + {VERSION}]
    jne .Lmiss
    add [rsp + {CYCLES}], rax
.Lredirect:
    mov eax, r8d
    mov r8, [rsp - 2*8]
    mov rdx, [rsp - 3*8]
    inc byte ptr [rsp + {HITS} + rax]
    test eax, eax
    jz .Lnull
    lea eax, [rax*4 - 4]
    add rax, [rsp + {OFFSET}]
    bswap rax
    or rax, rcx
    mov rcx, [rsp + {WORD_TARGET}]
    jmp .Lreturn
.Lnull:
    mov rax, rcx
    mov rcx, [rsp + {NULL_TARGET}]
.Lreturn:
    mov rsp, gs:12
    swapgs
    sysretq

.Lcheck_null:
    test rdi, rdi
    jnz .Lmiss
    cmp qword ptr [rsp + {NULL_TARGET}], 0
    jne .Lresume
.Lmiss:
    mov r8, [rsp - 2*8]
    mov rdx, [rsp - 3*8]
    mov rax, [rsp - 4*8]
    jmp .Lfull

.p2align 5
.global syscall_entry
syscall_entry:
    swapgs
    mov gs:12, rsp
    mov rsp, gs:20
.Lfull:
    push 0x100              # push trap_num
    # push general registers
    push r11                # push rflags
    push rcx                # push rip

.global trap_syscall_entry
trap_syscall_entry:
    push r15
    push r14
    push r13
    push r12
    push r11
    push r10
    push r9
    push r8
    push gs:12              # push rsp
    push rbp
    push rdi
    push rsi
    push rdx
    push rcx
    push rbx
    push rax

    # User RAX/RDX are saved. Sample before restoring the kernel registers.
    xor eax, eax
    cmp byte ptr [rip + {SAMPLE_USER_END}], 0
    je 2f
    rdtsc
    shl rdx, 32
    or rax, rdx
2:
    # restore callee-saved registers
    mov rsp, gs:4           # load kernel rsp <- TSS.sp0
    pop rbx

    pop rbx
    pop rbp
    pop r12
    pop r13
    pop r14
    pop r15

    # go back to Rust
    ret
