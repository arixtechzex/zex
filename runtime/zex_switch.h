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
#elif defined(_WIN32)
#define ZX_ASM_HEAD(n) \
    ".text\n.p2align 4\n.globl " #n "\n.def " #n "; .scl 2; .type 32; .endef\n.seh_proc " #n \
    "\n" #n ":\n"
#define ZX_ASM_TAIL(n) ".seh_endproc\n"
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

#elif defined(__x86_64__) && defined(_WIN32)

/* Windows keeps in the block of the thread (`gs`) where the stack is: its top, how far down
 * there is memory, where its addresses end, and how much of it whoever hears of an overflow
 * needs. The system reads and changes them when the stack grows, and unwinding refuses frames
 * outside, so they go with the stack. What a suspended stack has at `sp`: */
typedef struct zx_left {
    uint8_t xmm[160]; /* xmm6 to xmm15 */
    uint64_t base, limit, bottom, spared;
    uint64_t modes; /* MXCSR and the control word of the x87 */
    uint64_t r15, r14, r13, r12, rsi, rdi, rbx, rbp;
    void (*back)(void);
} zx_left;
_Static_assert(sizeof(zx_left) == 272, "as `zx_switch` writes it");

__asm__(ZX_ASM_HEAD(zx_switch)
        "pushq %rbp\n"
        ".seh_pushreg %rbp\n"
        "pushq %rbx\n"
        ".seh_pushreg %rbx\n"
        "pushq %rdi\n"
        ".seh_pushreg %rdi\n"
        "pushq %rsi\n"
        ".seh_pushreg %rsi\n"
        "pushq %r12\n"
        ".seh_pushreg %r12\n"
        "pushq %r13\n"
        ".seh_pushreg %r13\n"
        "pushq %r14\n"
        ".seh_pushreg %r14\n"
        "pushq %r15\n"
        ".seh_pushreg %r15\n"
        "subq $200, %rsp\n"
        ".seh_stackalloc 200\n"
        "movaps %xmm6, 0(%rsp)\n"
        ".seh_savexmm %xmm6, 0\n"
        "movaps %xmm7, 16(%rsp)\n"
        ".seh_savexmm %xmm7, 16\n"
        "movaps %xmm8, 32(%rsp)\n"
        ".seh_savexmm %xmm8, 32\n"
        "movaps %xmm9, 48(%rsp)\n"
        ".seh_savexmm %xmm9, 48\n"
        "movaps %xmm10, 64(%rsp)\n"
        ".seh_savexmm %xmm10, 64\n"
        "movaps %xmm11, 80(%rsp)\n"
        ".seh_savexmm %xmm11, 80\n"
        "movaps %xmm12, 96(%rsp)\n"
        ".seh_savexmm %xmm12, 96\n"
        "movaps %xmm13, 112(%rsp)\n"
        ".seh_savexmm %xmm13, 112\n"
        "movaps %xmm14, 128(%rsp)\n"
        ".seh_savexmm %xmm14, 128\n"
        "movaps %xmm15, 144(%rsp)\n"
        ".seh_savexmm %xmm15, 144\n"
        ".seh_endprologue\n"
        "movq %gs:0x08, %rax\n"
        "movq %gs:0x10, %r8\n"
        "movq %gs:0x1478, %r9\n"
        "movl %gs:0x1748, %r10d\n"
        "movq %rax, 160(%rsp)\n"
        "movq %r8, 168(%rsp)\n"
        "movq %r9, 176(%rsp)\n"
        "movq %r10, 184(%rsp)\n"
        "stmxcsr 192(%rsp)\n"
        "fnstcw 196(%rsp)\n"
        "movq %rsp, (%rcx)\n"
        "movq 160(%rdx), %rax\n"
        "movq 168(%rdx), %r8\n"
        "movq 176(%rdx), %r9\n"
        "movl 184(%rdx), %r10d\n"
        "movq %rax, %gs:0x08\n"
        "movq %r8, %gs:0x10\n"
        "movq %r9, %gs:0x1478\n"
        "movl %r10d, %gs:0x1748\n"
        "movq %rdx, %rsp\n"
        "ldmxcsr 192(%rsp)\n"
        "fldcw 196(%rsp)\n"
        "movaps 0(%rsp), %xmm6\n"
        "movaps 16(%rsp), %xmm7\n"
        "movaps 32(%rsp), %xmm8\n"
        "movaps 48(%rsp), %xmm9\n"
        "movaps 64(%rsp), %xmm10\n"
        "movaps 80(%rsp), %xmm11\n"
        "movaps 96(%rsp), %xmm12\n"
        "movaps 112(%rsp), %xmm13\n"
        "movaps 128(%rsp), %xmm14\n"
        "movaps 144(%rsp), %xmm15\n"
        "addq $200, %rsp\n"
        "popq %r15\n"
        "popq %r14\n"
        "popq %r13\n"
        "popq %r12\n"
        "popq %rsi\n"
        "popq %rdi\n"
        "popq %rbx\n"
        "popq %rbp\n"
        "ret\n" ZX_ASM_TAIL(zx_switch));

/* Nobody on the stack handled an exception, such as a bad address. On a thread's own stack the
 * system's first function does this: it asks the filter of the program, then reports it. */
EXCEPTION_DISPOSITION zx_stack_fault(EXCEPTION_RECORD *r, void *frame, CONTEXT *c, void *d);
EXCEPTION_DISPOSITION zx_stack_fault(EXCEPTION_RECORD *r, void *frame, CONTEXT *c, void *d) {
    (void)frame;
    (void)d;
    LONG what = UnhandledExceptionFilter(&(EXCEPTION_POINTERS){r, c});
    if (what == EXCEPTION_EXECUTE_HANDLER) {
        TerminateProcess(GetCurrentProcess(), r->ExceptionCode);
    }
    return what == EXCEPTION_CONTINUE_EXECUTION ? ExceptionContinueExecution
                                                : ExceptionContinueSearch;
}

/* Above it is a return address of 0, where every walk over the stack ends. */
__asm__(ZX_ASM_HEAD(zx_stack_first)
        ".seh_handler zx_stack_fault, @except\n"
        "subq $32, %rsp\n"
        ".seh_stackalloc 32\n"
        ".seh_endprologue\n"
        "movq %rbx, %rcx\n"
        "callq zx_task_begin\n"
        "ud2\n" ZX_ASM_TAIL(zx_stack_first));

/* The other stack may grow meanwhile, and what is suspended there has to hear of it. For a
 * panic and for Windows that stack ends with `zx_call_first`: a walk that went on to the frames
 * of the caller would leave the addresses of the stack it is on. */
void zx_call_first(void);
__asm__(ZX_ASM_HEAD(zx_call_on)
        "pushq %rbp\n"
        ".seh_pushreg %rbp\n"
        "pushq %rbx\n"
        ".seh_pushreg %rbx\n"
        "subq $40, %rsp\n"
        ".seh_stackalloc 40\n"
        "movq %rsp, %rbp\n"
        ".seh_setframe %rbp, 0\n"
        ".seh_endprologue\n"
        "movq %r8, %rbx\n"
        "movq %gs:0x08, %rax\n"
        "movq %gs:0x10, %r9\n"
        "movq %gs:0x1478, %r10\n"
        "movl %gs:0x1748, %r11d\n"
        "movq %rax, 0(%rbp)\n"
        "movq %r9, 8(%rbp)\n"
        "movq %r10, 16(%rbp)\n"
        "movq %r11, 24(%rbp)\n"
        "movq 160(%rbx), %rax\n"
        "movq 168(%rbx), %r9\n"
        "movq 176(%rbx), %r10\n"
        "movl 184(%rbx), %r11d\n"
        "movq %rax, %gs:0x08\n"
        "movq %r9, %gs:0x10\n"
        "movq %r10, %gs:0x1478\n"
        "movl %r11d, %gs:0x1748\n"
        "movq %rbx, %rsp\n"
        "pushq $0\n"
        "jmp zx_call_first\n"
        "zx_call_back:\n"
        "movq %gs:0x10, %r9\n"
        "movq %r9, 168(%rbx)\n"
        "movq 0(%rbp), %rax\n"
        "movq 8(%rbp), %r9\n"
        "movq 16(%rbp), %r10\n"
        "movl 24(%rbp), %r11d\n"
        "movq %rax, %gs:0x08\n"
        "movq %r9, %gs:0x10\n"
        "movq %r10, %gs:0x1478\n"
        "movl %r11d, %gs:0x1748\n"
        "movq %rbp, %rsp\n"
        "addq $40, %rsp\n"
        "popq %rbx\n"
        "popq %rbp\n"
        "ret\n" ZX_ASM_TAIL(zx_call_on)
        ZX_ASM_HEAD(zx_call_first)
        ".seh_handler zx_stack_fault, @except\n"
        "subq $40, %rsp\n"
        ".seh_stackalloc 40\n"
        ".seh_endprologue\n"
        "callq *%rdx\n"
        /* A jump right here would look like the end of a function, with its frame gone. */
        "nop\n"
        "jmp zx_call_back\n" ZX_ASM_TAIL(zx_call_first));

/* What a stack that nobody uses keeps at its top, for the next task: `zx_stack_make` can't know
 * how far it grew. The 0 is the return address of `zx_stack_first`. */
typedef struct zx_top {
    uint64_t zero[5];
    uint64_t limit, bottom, spared;
} zx_top;

static zx_top *zx_top_of(uintptr_t top) { return (zx_top *)top - 1; }

/* The task that was there has ended, and left its stack at `sp`. */
static void zx_stack_left(uintptr_t top, const void *sp) {
    zx_top_of(top)->limit = ((const zx_left *)sp)->limit;
}

/* `top` is a multiple of 16, and has a `zx_top` below it; `zx_stack_first` starts with that
 * stack pointer, so its call leaves it the way a call has to. */
static void *zx_stack_make(uintptr_t top, void *task) {
    const zx_top *t = zx_top_of(top);
    zx_left *s = (zx_left *)(uintptr_t)t - 1;
    *s = (zx_left){.base = top,
                   .limit = t->limit,
                   .bottom = t->bottom,
                   .spared = t->spared,
                   .modes = 0x1F80 | (uint64_t)0x037F << 32,
                   .rbx = (uint64_t)(uintptr_t)task,
                   .back = zx_stack_first};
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
