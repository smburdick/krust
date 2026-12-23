/*
 * qecbench.h: the decoder experiment as a C library (libqecbench.a).
 *
 * The same experiment as krust's `decode` command and the Linux bench:
 * sample code-capacity errors, decode each shot with union-find, check for
 * a logical failure, and time every decode. Same arguments, same failure
 * count on every platform; only the latency histogram differs, and that
 * difference is the measurement.
 *
 * Build (from the krust repository; the same target and profile as krust):
 *   cargo build -p qecbench --release --target aarch64-unknown-none-softfloat
 *   -> target/aarch64-unknown-none-softfloat/release/libqecbench.a
 *
 * One run at a time (the state is static; a second caller gets
 * QECBENCH_EBUSY). The program must define qecbench_panic.
 */
#ifndef QECBENCH_H
#define QECBENCH_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define QECBENCH_OK      0
#define QECBENCH_ECODE  -1 /* code is not "rep" or "surf" */
#define QECBENCH_ERANGE -2 /* d, p_ppm, n or seed out of range */
#define QECBENCH_EBUSY  -3 /* another call is using the library */
#define QECBENCH_ECLOCK -4 /* no clock (non-ARM host: qecbench_set_clock) */
#define QECBENCH_ENORUN -5 /* report/dump before any run */
#define QECBENCH_EWRITE -6 /* the write callback failed */

/*
 * Run n timed shots of `code` ("rep" or "surf") at distance d and error
 * rate p_ppm parts per million, after `warmup` untimed shots (krust's
 * default: qecbench_default_warmup()). Ranges: rep d in 2..32768, surf odd
 * d in 3..181 (streaming, below: 1025 and 45), p_ppm <= 1000000, n in
 * 1..4294967295, seed != 0. Stores the number of logical failures in
 * *failures (may be NULL).
 */
int qecbench_run(const char *code, uint32_t d, uint64_t p_ppm, uint64_t n,
                 uint64_t seed, uint64_t warmup, uint64_t *failures);

uint64_t qecbench_default_warmup(void);

/* Output: write(ctx, text, len) appends len bytes (no NUL); returns 0 on
 * success. */
typedef int (*qecbench_write_fn)(void *ctx, const char *text, size_t len);

/* The last run's results, line for line as krust's `decode` prints them. */
int qecbench_report(qecbench_write_fn write, void *ctx);

/* The last run's histogram as CSV (krust's `hist`, the bench's --dump). */
int qecbench_dump(qecbench_write_fn write, void *ctx);

/*
 * Streaming (krust's `stream` command): one CPU plays the hardware and
 * another decodes, as a real-time decoder must. Run the two calls at the
 * same time on two CPUs, with the same code, d, n and warmup; either may
 * start first.
 *
 * qecbench_stream_produce publishes warmup + n syndromes, sampled exactly
 * as qecbench_run samples them, one due every period_ns nanoseconds (0: as
 * fast as the decoder takes them), through a 64-shot queue. It returns
 * once the last one is published.
 *
 * qecbench_stream_consume decodes them as they arrive (polling), timing
 * each shot from when it was due to its correction (latency) and its decode
 * alone, and stores the logical failures in *failures (may be NULL): the
 * same count as qecbench_run's for the same arguments.
 *
 * Each side has its own state and lock (QECBENCH_EBUSY if it is already
 * running); the produce side also returns QECBENCH_EBUSY if shots are left
 * in the queue from a run whose decoder stopped early.
 */
int qecbench_stream_produce(const char *code, uint32_t d, uint64_t p_ppm,
                            uint64_t n, uint64_t seed, uint64_t warmup,
                            uint64_t period_ns);
int qecbench_stream_consume(const char *code, uint32_t d, uint64_t n,
                            uint64_t warmup, uint64_t *failures);

/* The last stream run, once both sides have finished it (else
 * QECBENCH_ENORUN): its results line for line as krust's `stream` prints
 * them (the caller adds which CPUs and conditions), or its latency and
 * decode-time histograms as CSV. */
int qecbench_stream_report(qecbench_write_fn write, void *ctx);
int qecbench_stream_dump(qecbench_write_fn write, void *ctx);

/* The clock used for timing: on AArch64 the generic timer's virtual
 * counter (CNTVCT_EL0, at CNTFRQ_EL0 Hz), read as krust reads it. */
uint64_t qecbench_now(void);
uint64_t qecbench_freq(void);

/* Replace the clock (NULL: back to the counter). Only for testing on
 * non-ARM hosts, which have no built-in clock. */
void qecbench_set_clock(uint64_t (*now)(void), uint64_t freq);

/* Defined by the program: print msg (len bytes, no NUL) and stop. */
void qecbench_panic(const char *msg, size_t len) __attribute__((noreturn));

#ifdef __cplusplus
}
#endif

#endif /* QECBENCH_H */
