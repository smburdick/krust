/*
 * The decoder experiment under FreeRTOS, for comparison with krust's
 * `decode1` and the Linux bench. Bare metal on QEMU virt, at EL1.
 *
 * The experiment comes from QEMU's -append (the device tree's
 * /chosen/bootargs), as the Linux bench's does:
 *
 *   <rep|surf> <d> <p_ppm> <n> <seed> [--warmup N] [--dump] [--irqoff]
 *                                      [--stream PERIOD_NS]
 *
 * It runs in a FreeRTOS task at the highest priority, with the 1 kHz tick
 * interrupting it (or, with --irqoff, with interrupts masked for the whole
 * run: krust's decode1 conditions).
 *
 * With --stream, krust's `stream` command: CPU 1 plays the hardware, bare
 * metal and outside FreeRTOS (which runs on CPU 0 only), publishing one
 * syndrome every PERIOD_NS nanoseconds, and the FreeRTOS task decodes them
 * as they arrive, under the same tick or --irqoff conditions. Only the
 * decoding side runs under the OS, as in krust (core 1 decodes there). The experiment is libqecbench.a, the
 * decoder built for krust's target; this file is the board support around
 * it: MMU, interrupt controller, timer tick, UART output, power-off.
 * Output matches the Linux bench's, with "freertos:" for "bench:".
 */

#include <stddef.h>
#include <stdint.h>

#include "FreeRTOS.h"
#include "task.h"
#include "qecbench.h"

/* QEMU virt */
#define UART0       0x09000000UL /* PL011 */
#define GICD        0x08000000UL
#define GICC        0x08010000UL /* GICv2 CPU interface */
#define GICR_SGI    0x080B0000UL /* GICv3: CPU 0's redistributor, SGI/PPI frame */
#define DTB         0x40000000UL /* where QEMU puts the device tree */
#define TIMER_IRQ   27           /* virtual timer (PPI 11) */

#define REG32(a)    (*(volatile uint32_t *)(a))
#define REG8(a)     (*(volatile uint8_t *)(a))

/* -- output ----------------------------------------------------------- */

static void putc_(char c)
{
    while (REG32(UART0 + 0x18) & (1u << 5)) /* FR.TXFF: FIFO full */
        ;
    REG32(UART0) = (uint32_t)c;
}

static void write_(const char *s, size_t n)
{
    for (size_t i = 0; i < n; i++) {
        if (s[i] == '\n')
            putc_('\r');
        putc_(s[i]);
    }
}

static void puts_(const char *s)
{
    while (*s) {
        if (*s == '\n')
            putc_('\r');
        putc_(*s++);
    }
}

static void putu(uint64_t v)
{
    char b[21];
    int i = 20;
    b[i] = 0;
    do {
        b[--i] = (char)('0' + v % 10);
        v /= 10;
    } while (v);
    puts_(b + i);
}

static void putx(uint64_t v)
{
    puts_("0x");
    for (int s = 60; s >= 0; s -= 4)
        putc_("0123456789abcdef"[(v >> s) & 15]);
}

static int to_uart(void *ctx, const char *text, size_t len)
{
    (void)ctx;
    write_(text, len);
    return 0;
}

static void __attribute__((noreturn)) poweroff(void)
{
    /* PSCI SYSTEM_OFF; QEMU virt at EL1 takes PSCI calls through HVC */
    register uint64_t x0 __asm__("x0") = 0x84000008;
    __asm__ volatile("hvc #0" : "+r"(x0) : : "memory");
    for (;;)
        __asm__ volatile("wfi");
}

void qecbench_panic(const char *msg, size_t len)
{
    write_(msg, len);
    puts_("\n");
    poweroff();
}

void vAssertCalled(const char *file, unsigned long line)
{
    puts_("freertos: assertion failed: ");
    puts_(file);
    puts_(":");
    putu(line);
    puts_("\n");
    poweroff();
}

/* From start.S: an exception that isn't FreeRTOS's. */
void vFault(uint64_t kind, uint64_t esr, uint64_t elr, uint64_t far)
{
    static const char *const kinds[] = {
        "synchronous (task)", "synchronous (handler)", "FIQ", "SError",
        "from a lower EL"};
    puts_("freertos: unexpected exception, ");
    puts_(kinds[kind < 5 ? kind : 4]);
    puts_(": ESR ");
    putx(esr);
    puts_(" ELR ");
    putx(elr);
    puts_(" FAR ");
    putx(far);
    puts_("\n");
    poweroff();
}

/* -- MMU: identity map, RAM normal write-back cacheable (as krust) ------ */

static uint64_t l1[512] __attribute__((aligned(4096)));

static void mmu_tables(void)
{
    const uint64_t af = 1ull << 10, ish = 3ull << 8, xn = 3ull << 53;
    /* 1 GB blocks: 0-1 GB devices (GIC, UART), 1-2 GB RAM */
    l1[0] = 0x00000000ull | af | xn | (0ull << 2) | 1;  /* attr 0: device */
    l1[1] = 0x40000000ull | af | ish | (1ull << 2) | 1; /* attr 1: normal */
}

/* Turn on this CPU's MMU and caches with the shared table (both CPUs use
 * the same one, so RAM is inner-shareable write-back on both: coherent). */
static void mmu_enable(void)
{
    uint64_t mair = 0x00 | (0xffull << 8);  /* nGnRnE; normal WB RW-allocate */
    uint64_t tcr = 32                       /* T0SZ: 4 GB of VA, from level 1 */
                   | (1ull << 8) | (1ull << 10) /* walks: WB cacheable */
                   | (3ull << 12)               /* inner shareable */
                   | (1ull << 23);              /* no TTBR1 walks */
    __asm__ volatile(
        "dsb ish\n"
        "msr mair_el1, %0\n"
        "msr tcr_el1, %1\n"
        "msr ttbr0_el1, %2\n"
        "isb\n"
        "tlbi vmalle1\n"
        "dsb ish\n"
        "isb\n"
        : : "r"(mair), "r"(tcr), "r"(l1) : "memory");
    uint64_t sctlr;
    __asm__ volatile("mrs %0, sctlr_el1" : "=r"(sctlr));
    sctlr |= (1u << 0) | (1u << 2) | (1u << 12); /* M, C, I */
    sctlr &= ~(uint64_t)(1u << 1);               /* no alignment checks */
    __asm__ volatile("msr sctlr_el1, %0\nisb" : : "r"(sctlr) : "memory");
}

/* -- CPU 1: the hardware side of --stream ------------------------------- */

void _start_cpu1(void); /* start.S */
void cpu1_main(void);

/* CPU 0 -> CPU 1: start producing. CPU 1 -> CPU 0: up, done (+ result). */
static volatile int cpu1_up, cpu1_go, cpu1_done, cpu1_ret;

static int64_t psci_cpu_on(uint64_t mpidr, void (*entry)(void))
{
    register uint64_t x0 __asm__("x0") = 0xc4000003; /* CPU_ON, SMC64 */
    register uint64_t x1 __asm__("x1") = mpidr;
    register uint64_t x2 __asm__("x2") = (uint64_t)entry;
    register uint64_t x3 __asm__("x3") = 0;
    __asm__ volatile("hvc #0" : "+r"(x0) : "r"(x1), "r"(x2), "r"(x3) : "memory");
    return (int64_t)x0;
}

/* -- interrupts: GICv2 and the tick ------------------------------------- */

static uint64_t tick_period;

#ifndef GIC_V3
/* GICv2 (QEMU virt's gic-version=2), with the ARM_AARCH64 port. */
#define TIMER_PRIO_REG  (GICD + 0x400 + TIMER_IRQ) /* GICD_IPRIORITYR */
#define TIMER_EN_REG    (GICD + 0x100)             /* GICD_ISENABLER0 */

static void gic_init(void)
{
    REG32(GICD + 0x000) = 1;      /* GICD_CTLR: enable */
    REG32(GICC + 0x004) = 0xff;   /* GICC_PMR: all priorities */
    REG32(GICC + 0x008) = 0;      /* GICC_BPR: as the port requires */
    REG32(GICC + 0x000) = 1;      /* GICC_CTLR: enable */
}
#else
/* GICv3 (gic-version=3, the only one QEMU emulates under Apple's
 * hypervisor), with the ARM_AARCH64_SRE port: CPU interface as system
 * registers, the timer's PPI in CPU 0's redistributor. One security state
 * (GICD_CTLR.DS = 1, QEMU's default), everything in group 1. */
#define GICR_RD         (GICR_SGI - 0x10000)
#define TIMER_PRIO_REG  (GICR_SGI + 0x400 + TIMER_IRQ) /* GICR_IPRIORITYR */
#define TIMER_EN_REG    (GICR_SGI + 0x100)             /* GICR_ISENABLER0 */

static void gic_init(void)
{
    REG32(GICD + 0x000) = 1u << 4;              /* GICD_CTLR: ARE */
    while (REG32(GICD + 0x000) & (1u << 31))    /* RWP */
        ;
    REG32(GICD + 0x000) = (1u << 4) | (1u << 1); /* + EnableGrp1 */
    while (REG32(GICD + 0x000) & (1u << 31))
        ;
    REG32(GICR_RD + 0x014) &= ~(1u << 1);       /* GICR_WAKER: wake up */
    while (REG32(GICR_RD + 0x014) & (1u << 2))  /* ChildrenAsleep */
        ;
    REG32(GICR_SGI + 0x080) |= 1u << TIMER_IRQ; /* GICR_IGROUPR0: group 1 */
    uint64_t sre;
    __asm__ volatile("mrs %0, S3_0_C12_C12_5" : "=r"(sre));          /* ICC_SRE_EL1 */
    __asm__ volatile("msr S3_0_C12_C12_5, %0\nisb" : : "r"(sre | 1));
    __asm__ volatile("msr S3_0_C4_C6_0, %0" : : "r"(0xffull));       /* ICC_PMR_EL1 */
    __asm__ volatile("msr S3_0_C12_C12_3, xzr");                     /* ICC_BPR1_EL1 */
    __asm__ volatile("msr S3_0_C12_C12_7, %0\nisb" : : "r"(1ull));   /* ICC_IGRPEN1_EL1 */
}
#endif

/* Called by the port as it starts the scheduler, interrupts off. */
void vSetupTickInterrupt(void)
{
    uint64_t freq;
    __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(freq));
    tick_period = freq / configTICK_RATE_HZ;
    /* the lowest priority FreeRTOS allows for its tick */
    REG8(TIMER_PRIO_REG) =
        (uint8_t)(portLOWEST_USABLE_INTERRUPT_PRIORITY << portPRIORITY_SHIFT);
    REG32(TIMER_EN_REG) = 1u << TIMER_IRQ;
    uint64_t now;
    __asm__ volatile("isb\nmrs %0, cntvct_el0" : "=r"(now));
    __asm__ volatile("msr cntv_cval_el0, %0\n"
                     "msr cntv_ctl_el0, %1\n"
                     "isb" : : "r"(now + tick_period), "r"(1ull) : "memory");
}

/* Called by FreeRTOS_Tick_Handler: the next tick one period after the
 * last one was due, so the rate is exactly configTICK_RATE_HZ however late
 * each interrupt is handled. If more than a period has been missed (after
 * an --irqoff run), skip ahead instead of firing the backlog. */
void vClearTickInterrupt(void)
{
    uint64_t now, due;
    __asm__ volatile("isb\nmrs %0, cntvct_el0" : "=r"(now));
    __asm__ volatile("mrs %0, cntv_cval_el0" : "=r"(due));
    due += tick_period;
    if (due <= now)
        due = now + tick_period;
    __asm__ volatile("msr cntv_cval_el0, %0\nisb" : : "r"(due) : "memory");
}

void FreeRTOS_Tick_Handler(void); /* port.c */
void vApplicationIRQHandler(uint32_t iar);

/* Called by the port's FreeRTOS_IRQ_Handler with the acknowledged ID. */
void vApplicationIRQHandler(uint32_t iar)
{
    if ((iar & 0x3ff) == TIMER_IRQ)
        FreeRTOS_Tick_Handler();
}

/* -- arguments: QEMU's -append, from the device tree ------------------- */

static uint32_t be32(const uint8_t *p)
{
    return (uint32_t)p[0] << 24 | (uint32_t)p[1] << 16 | (uint32_t)p[2] << 8 | p[3];
}

static int streq(const char *a, const char *b)
{
    while (*a && *a == *b)
        a++, b++;
    return *a == *b;
}

static size_t slen(const char *s)
{
    size_t n = 0;
    while (s[n])
        n++;
    return n;
}

/* /chosen/bootargs, or NULL. */
static const char *bootargs(void)
{
    const uint8_t *fdt = (const uint8_t *)DTB;
    if (be32(fdt) != 0xd00dfeed)
        return NULL;
    const uint8_t *p = fdt + be32(fdt + 8);
    const char *strings = (const char *)fdt + be32(fdt + 12);
    int depth = 0, chosen = 0;
    for (;;) {
        uint32_t tok = be32(p);
        p += 4;
        if (tok == 1) { /* FDT_BEGIN_NODE */
            const char *name = (const char *)p;
            depth++;
            if (depth == 2 && streq(name, "chosen"))
                chosen = 1;
            p += (slen(name) + 4) & ~(size_t)3;
        } else if (tok == 2) { /* FDT_END_NODE */
            if (depth == 2)
                chosen = 0;
            depth--;
        } else if (tok == 3) { /* FDT_PROP */
            uint32_t len = be32(p), nameoff = be32(p + 4);
            p += 8;
            if (chosen && streq(strings + nameoff, "bootargs"))
                return (const char *)p;
            p += (len + 3) & ~(uint32_t)3;
        } else if (tok != 4) { /* FDT_NOP; anything else: FDT_END */
            return NULL;
        }
    }
}

struct opts {
    const char *code;
    uint64_t d, p_ppm, n, seed, warmup, period_ns;
    int dump, irqoff, stream;
};

static struct opts O;
static char args[256];

static int number(const char *s, uint64_t *v)
{
    if (*s < '0' || *s > '9')
        return 0;
    for (*v = 0; *s >= '0' && *s <= '9'; s++)
        *v = *v * 10 + (uint64_t)(*s - '0');
    return *s == 0;
}

static int parse(const char *line)
{
    char *argv[16];
    int argc = 0, npos = 0;
    const char *pos[5];
    size_t i = 0;

    if (!line)
        return 0;
    for (; line[i] && i < sizeof(args) - 1; i++)
        args[i] = line[i];
    args[i] = 0;
    for (char *s = args; *s && argc < 16;) {
        while (*s == ' ')
            *s++ = 0;
        if (*s)
            argv[argc++] = s;
        while (*s && *s != ' ')
            s++;
    }

    O.warmup = qecbench_default_warmup();
    for (int a = 0; a < argc; a++) {
        if (streq(argv[a], "--warmup") && a + 1 < argc && number(argv[a + 1], &O.warmup))
            a++;
        else if (streq(argv[a], "--dump"))
            O.dump = 1;
        else if (streq(argv[a], "--irqoff"))
            O.irqoff = 1;
        else if (streq(argv[a], "--stream") && a + 1 < argc && number(argv[a + 1], &O.period_ns))
            O.stream = 1, a++;
        else if (argv[a][0] == '-' || npos == 5)
            return 0;
        else
            pos[npos++] = argv[a];
    }
    if (npos != 5)
        return 0;
    O.code = pos[0];
    return number(pos[1], &O.d) && number(pos[2], &O.p_ppm) &&
           number(pos[3], &O.n) && number(pos[4], &O.seed) && O.d <= 0xffffffffu;
}

/* -- the experiment ---------------------------------------------------- */

/* CPU 1 (from start.S): MMU on, wait for the go, publish every shot. */
void cpu1_main(void)
{
    mmu_enable();
    __atomic_store_n(&cpu1_up, 1, __ATOMIC_RELEASE);
    __asm__ volatile("sev");
    while (!__atomic_load_n(&cpu1_go, __ATOMIC_ACQUIRE))
        __asm__ volatile("wfe");
    cpu1_ret = qecbench_stream_produce(O.code, (uint32_t)O.d, O.p_ppm, O.n, O.seed,
                                       O.warmup, O.period_ns);
    __atomic_store_n(&cpu1_done, 1, __ATOMIC_RELEASE);
    __asm__ volatile("sev");
}

static const char *error(int ret)
{
    switch (ret) {
    case QECBENCH_ECODE: return "unknown code: rep or surf";
    case QECBENCH_ERANGE: return "argument out of range";
    case QECBENCH_EBUSY: return "busy";
    default: return "error";
    }
}

/* --stream: decode what CPU 1 publishes, in this task. */
static void stream_task(void)
{
    uint64_t fails = 0, t0, t1;
    TickType_t k0, k1;
    int ret;

    k0 = xTaskGetTickCount();
    if (O.irqoff)
        __asm__ volatile("msr daifset, #2" : : : "memory");
    t0 = qecbench_now();
    __atomic_store_n(&cpu1_go, 1, __ATOMIC_RELEASE);
    __asm__ volatile("sev");
    ret = qecbench_stream_consume(O.code, (uint32_t)O.d, O.n, O.warmup, &fails);
    t1 = qecbench_now();
    k1 = xTaskGetTickCount();
    if (O.irqoff)
        __asm__ volatile("msr daifclr, #2" : : : "memory");

    if (ret != QECBENCH_OK) {
        puts_("freertos: decoding failed (");
        puts_(error(ret));
        puts_(")\n");
        poweroff();
    }
    while (!__atomic_load_n(&cpu1_done, __ATOMIC_ACQUIRE))
        ; /* the producer's last bookkeeping after its last shot */
    if (cpu1_ret != QECBENCH_OK) {
        puts_("freertos: producing on CPU 1 failed (");
        puts_(error(cpu1_ret));
        puts_(")\n");
        poweroff();
    }

    qecbench_stream_report(to_uart, NULL);
    puts_(O.irqoff ? "freertos: syndromes from CPU 1 (bare metal, interrupts masked) "
                     "to CPU 0 (FreeRTOS task, interrupts masked)\n"
                   : "freertos: syndromes from CPU 1 (bare metal, interrupts masked) "
                     "to CPU 0 (FreeRTOS task, 1 kHz tick on)\n");
    puts_("freertos: timer ticks during run: ");
    putu(k1 - k0);
    puts_("\nfreertos: whole run (warm-up, sampling, decoding) took ");
    putu((t1 - t0) * 1000 / qecbench_freq());
    puts_(" ms\n");
    if (O.dump)
        qecbench_stream_dump(to_uart, NULL);
    poweroff();
}

static void decoder_task(void *unused)
{
    uint64_t fails = 0, t0, t1;
    TickType_t k0, k1;
    int ret;
    (void)unused;

#ifdef GIC_V3
    puts_("freertos: FreeRTOS Kernel " tskKERNEL_VERSION_NUMBER
          ", ARM_AARCH64_SRE port (GICv3) at EL1, tick ");
#else
    puts_("freertos: FreeRTOS Kernel " tskKERNEL_VERSION_NUMBER
          ", ARM_AARCH64 port (GICv2) at EL1, tick ");
#endif
    putu(configTICK_RATE_HZ);
    puts_(" Hz\nfreertos: counter ");
    putu(qecbench_freq());
    puts_(" Hz\nfreertos: config: ");
    puts_(O.irqoff ? "irqoff\n" : "tick\n");
    if (O.stream)
        stream_task(); /* doesn't return */

    k0 = xTaskGetTickCount();
    if (O.irqoff)
        __asm__ volatile("msr daifset, #2" : : : "memory");
    t0 = qecbench_now();
    ret = qecbench_run(O.code, (uint32_t)O.d, O.p_ppm, O.n, O.seed, O.warmup, &fails);
    t1 = qecbench_now();
    k1 = xTaskGetTickCount(); /* before unmasking: the pending tick isn't the run's */
    if (O.irqoff)
        __asm__ volatile("msr daifclr, #2" : : : "memory");

    if (ret != QECBENCH_OK) {
        puts_("freertos: run failed (");
        puts_(error(ret));
        puts_(")\n");
        poweroff();
    }

    /* the first lines match krust's `decode` output exactly */
    qecbench_report(to_uart, NULL);
    puts_("freertos: ran on CPU 0, the only CPU FreeRTOS runs on\n");
    puts_("freertos: timer ticks during run: ");
    putu(k1 - k0);
    puts_("\nfreertos: whole run (warm-up, sampling, decoding) took ");
    putu((t1 - t0) * 1000 / qecbench_freq());
    puts_(" ms\n");
    if (O.dump)
        qecbench_dump(to_uart, NULL);
    poweroff();
}

int main(void)
{
    mmu_tables();
    mmu_enable();
    if (!parse(bootargs())) {
        puts_("freertos: bad or missing arguments (QEMU -append):\n"
              "  <rep|surf> <d> <p_ppm> <n> <seed> [--warmup N] [--dump] [--irqoff]\n"
              "  [--stream PERIOD_NS]\n");
        poweroff();
    }
    if (O.stream) {
        int64_t r = psci_cpu_on(1, _start_cpu1);
        uint64_t t0 = qecbench_now();
        while (r == 0 && !__atomic_load_n(&cpu1_up, __ATOMIC_ACQUIRE))
            if (qecbench_now() - t0 > qecbench_freq()) /* 1 s */
                r = -1;
        if (r != 0) {
            puts_("freertos: --stream needs a second CPU (QEMU -smp 2); CPU 1 did not start\n");
            poweroff();
        }
    }
    gic_init();
    if (xTaskCreate(decoder_task, "decoder", 4096, NULL, configMAX_PRIORITIES - 1, NULL) != pdPASS) {
        puts_("freertos: could not create the decoder task\n");
        poweroff();
    }
    vTaskStartScheduler(); /* doesn't return */
    puts_("freertos: scheduler did not start\n");
    poweroff();
}
