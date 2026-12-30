/* From one stack to another. Only zex_task.c includes it.
 *
 * `zx_switch(save, to)` pushes what the callee has to preserve in a call onto the
 * current stack, writes where that is to `*save`, and continues on the stack that
 * an earlier `zx_switch` left at `to`. `zx_stack_make` writes what it finds there
 * the first time, with the floating-point mode a program starts with, whatever mode
 * the creator of the stack is in. */
#ifndef ZEX_SWITCH_H
#define ZEX_SWITCH_H

#include <stdint.h>

#if defined(__APPLE__)
#define ZX_ASM_NAME(n) "_" #n
#define ZX_ASM_HEAD(n) ".text\n.p2align 2\n.globl _" #n "\n_" #n ":\n"
#define ZX_ASM_TAIL(n) ""
#else
#define ZX_ASM_NAME(n) #n
#define ZX_ASM_HEAD(n) \
    ".text\n.p2align 4\n.globl " #n "\n.hidden " #n "\n.type " #n ", %function\n" #n ":\n"
#define ZX_ASM_TAIL(n) ".size " #n ", . - " #n "\n"
#endif

void zx_switch(void **save, void *to);
/* Where a new stack begins: calls `zx_task_begin` with the
 * task. Nothing is above it. */
void zx_stack_first(void);
/* Calls `f(arg)` on the stack suspended at `sp`, below everything it has there. An
 * ordinary call and return, which cost less than two `zx_switch`. */
void zx_call_on(void *arg, void (*f)(void *), void *sp);

#if defined(__aarch64__)

/* FPCR (the rounding mode, flush to zero, traps) belongs to whoever runs, as do MXCSR
 * and the x87 control word on x86-64. `msr fpcr` is slow and the value is nearly
 * always the same, so it is only written when it differs. The word beside it is zero,
 * as FPCR mostly is: the copy of a stack that is put away leaves out zeros. */
__asm__(ZX_ASM_HEAD(zx_switch)
        ".cfi_startproc\n"
        "sub sp, sp, #176\n"
        "stp x19, x20, [sp, #0]\n"
        "stp x21, x22, [sp, #16]\n"
        "stp x23, x24, [sp, #32]\n"
        "stp x25, x26, [sp, #48]\n"
        "stp x27, x28, [sp, #64]\n"
        "stp x29, x30, [sp, #80]\n"
        "stp d8, d9, [sp, #96]\n"
        "stp d10, d11, [sp, #112]\n"
        "stp d12, d13, [sp, #128]\n"
        "stp d14, d15, [sp, #144]\n"
        "mrs x9, fpcr\n"
        "stp x9, xzr, [sp, #160]\n"
        "mov x10, sp\n"
        "str x10, [x0]\n"
        "mov sp, x1\n"
        "ldr x11, [sp, #160]\n"
        "cmp x11, x9\n"
        "b.eq 1f\n"
        "msr fpcr, x11\n"
        "1:\n"
        "ldp x19, x20, [sp, #0]\n"
        "ldp x21, x22, [sp, #16]\n"
        "ldp x23, x24, [sp, #32]\n"
        "ldp x25, x26, [sp, #48]\n"
        "ldp x27, x28, [sp, #64]\n"
        "ldp x29, x30, [sp, #80]\n"
        "ldp d8, d9, [sp, #96]\n"
        "ldp d10, d11, [sp, #112]\n"
        "ldp d12, d13, [sp, #128]\n"
        "ldp d14, d15, [sp, #144]\n"
        "add sp, sp, #176\n"
        "ret\n"
        ".cfi_endproc\n" ZX_ASM_TAIL(zx_switch));

__asm__(ZX_ASM_HEAD(zx_stack_first)
        ".cfi_startproc\n"
        ".cfi_undefined x30\n"
        "mov x0, x19\n"
        "bl " ZX_ASM_NAME(zx_task_begin) "\n"
        "brk #1\n"
        ".cfi_endproc\n" ZX_ASM_TAIL(zx_stack_first));

__asm__(ZX_ASM_HEAD(zx_call_on)
        ".cfi_startproc\n"
        "stp x29, x30, [sp, #-16]!\n"
        ".cfi_def_cfa_offset 16\n"
        ".cfi_offset x29, -16\n"
        ".cfi_offset x30, -8\n"
        "mov x29, sp\n"
        ".cfi_def_cfa x29, 16\n"
        "mov sp, x2\n"
        "blr x1\n"
        "mov sp, x29\n"
        ".cfi_def_cfa sp, 16\n"
        "ldp x29, x30, [sp], #16\n"
        ".cfi_def_cfa_offset 0\n"
        ".cfi_restore x29\n"
        ".cfi_restore x30\n"
        "ret\n"
        ".cfi_endproc\n" ZX_ASM_TAIL(zx_call_on));

/* `top` is a multiple of 16. */
static void *zx_stack_make(uintptr_t top, void *task) {
    uint64_t *s = (uint64_t *)(top - 176);
    for (int i = 0; i < 22; i += 1) {
        s[i] = 0;
    }
    s[0] = (uint64_t)(uintptr_t)task;
    s[11] = (uint64_t)(uintptr_t)zx_stack_first;
    return s;
}

#elif defined(__x86_64__)

__asm__(ZX_ASM_HEAD(zx_switch)
        ".cfi_startproc\n"
        "pushq %rbp\n"
        "pushq %rbx\n"
        "pushq %r12\n"
        "pushq %r13\n"
        "pushq %r14\n"
        "pushq %r15\n"
        "subq $8, %rsp\n"
        "stmxcsr (%rsp)\n"
        "fnstcw 4(%rsp)\n"
        "movq %rsp, (%rdi)\n"
        "movq %rsi, %rsp\n"
        "ldmxcsr (%rsp)\n"
        "fldcw 4(%rsp)\n"
        "addq $8, %rsp\n"
        "popq %r15\n"
        "popq %r14\n"
        "popq %r13\n"
        "popq %r12\n"
        "popq %rbx\n"
        "popq %rbp\n"
        "ret\n"
        ".cfi_endproc\n" ZX_ASM_TAIL(zx_switch));

__asm__(ZX_ASM_HEAD(zx_stack_first)
        ".cfi_startproc\n"
        ".cfi_undefined %rip\n"
        "movq %rbx, %rdi\n"
        "callq " ZX_ASM_NAME(zx_task_begin) "\n"
        "ud2\n"
        ".cfi_endproc\n" ZX_ASM_TAIL(zx_stack_first));

__asm__(ZX_ASM_HEAD(zx_call_on)
        ".cfi_startproc\n"
        "pushq %rbp\n"
        ".cfi_def_cfa_offset 16\n"
        ".cfi_offset %rbp, -16\n"
        "movq %rsp, %rbp\n"
        ".cfi_def_cfa_register %rbp\n"
        "movq %rdx, %rsp\n"
        "callq *%rsi\n"
        "movq %rbp, %rsp\n"
        "popq %rbp\n"
        ".cfi_def_cfa %rsp, 8\n"
        "ret\n"
        ".cfi_endproc\n" ZX_ASM_TAIL(zx_call_on));

/* `top` is a multiple of 16; `zx_stack_first` starts with that stack pointer, so its
 * call leaves it the way a call has to. */
static void *zx_stack_make(uintptr_t top, void *task) {
    uint64_t *s = (uint64_t *)(top - 64);
    s[0] = 0x1F80 | (uint64_t)0x037F << 32; /* MXCSR and the control word of the x87 */
    s[1] = s[2] = s[3] = s[4] = 0;
    s[5] = (uint64_t)(uintptr_t)task; /* rbx */
    s[6] = 0;                         /* rbp */
    s[7] = (uint64_t)(uintptr_t)zx_stack_first;
    return s;
}

#else
#error "tasks are not made for this processor yet"
#endif

#endif
