/* SPDX-License-Identifier: MPL-2.0 */
/* Standalone KVM fixture, never linked into the kernel. Only fixed guest code
 * runs here. No devices, interrupts, guest processes or external syscall ABI. */
.intel_syntax noprefix
.section .rodata
.global cost_start, cost_end, cost_user
.global cost_min, cost_gs, cost_save, cost_sample, cost_redirect
.global cost_loop, cost_call, cost_load, cost_syscall
cost_start:
.macro enter
    test eax, eax
    jz .Ldone
    cmp rcx, 0x5000 + (.Lresume - cost_start)
    jne .Lbad
    test r11, 0x10100
    jnz .Lbad
.endm

cost_min:
    enter
    mov eax, 1234
    sysretq

.balign 64
cost_gs:
    enter
    swapgs
    mov eax, 1234
    swapgs
    sysretq

.macro save name,sample
.balign 64
\name:
    enter
    swapgs
    mov gs:12, rsp
    mov rsp, gs:20
    push 0x100
    push r11
    push rcx
    .irp reg,r15,r14,r13,r12,r11,r10,r9,r8
        push \reg
    .endr
    push qword ptr gs:12
    .irp reg,rbp,rdi,rsi,rdx,rcx,rbx,rax
        push \reg
    .endr
    mov qword ptr [rsp], 1234
    .if \sample
        // Timestamp pair and local accumulation only, not a timer implementation.
        rdtsc
        shl rdx, 32
        or rax, rdx
        mov rbx, rax
        rdtsc
        shl rdx, 32
        or rax, rdx
        sub rax, rbx
        add gs:56, rax
    .endif
    .irp reg,rax,rbx,rcx,rdx,rsi,rdi,rbp
        pop \reg
    .endr
    add rsp, 8
    .irp reg,r8,r9,r10,r11,r12,r13,r14,r15
        pop \reg
    .endr
    mov rsp, gs:12
    swapgs
    sysretq
.endm
save cost_save,0
save cost_sample,1

.balign 64
cost_redirect:
    enter
    swapgs
    cmp rax, 39
    jne .Lbad
    cmp qword ptr gs:36, 0
    jne .Lbad
    mov rax, rcx
    or rax, gs:28
    mov rcx, gs:44
    swapgs
    sysretq

.Ldone:
    hlt
.Lbad:
    ud2

/* The user code is on its own RX page at 0x8000. */
.org 0x3000
cost_user:
.macro stamp
    lfence
    rdtsc
    lfence
    shl rdx, 32
    or rax, rdx
.endm

.macro run name,op
.balign 64
\name:
    mov ax, cs
    cmp ax, 0x23
    jne .Lfailed
    stamp
    mov r9, rax
1:
    mov eax, 39
    .ifc \op,loop
        mov eax, 1234
    .endif
    .ifc \op,call
        call .Lfunction
    .endif
    .ifc \op,load
        mov eax, dword ptr [0x9004]
    .endif
    .ifc \op,syscall
        syscall
    .Lresume:
    .endif
    cmp eax, 1234
    jne .Lfailed
    dec r8
    jnz 1b
    stamp
    sub rax, r9
    mov r10, rax
    xor eax, eax
    syscall
.endm

run cost_loop,loop
run cost_call,call
run cost_load,load
run cost_syscall,syscall
.Lfunction:
    mov eax, 1234
    ret
.Lfailed:
    ud2
cost_end:
.section .note.GNU-stack,"",@progbits
