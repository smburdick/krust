/*
 * qecbench: the decoder experiment under NuttX (or any POSIX system), for
 * comparison with krust's `decode` and the Linux bench.
 *
 *   qecbench <rep|surf> <d> <p_ppm> <n> <seed> [options]
 *
 * The experiment itself is libqecbench.a (the qecbench crate): the same
 * Rust code, compiled for the same target, as in krust. This file only
 * parses arguments, sets up scheduling, and prints. Output matches the
 * Linux bench's, with "qecbench:" in place of "bench:", so bench/plot.py
 * reads it.
 *
 * Builds as a NuttX app (bench/nuttx/run.sh does it) and, for testing the
 * library, on Linux or macOS:
 *   cc -O2 -I qecbench bench/nuttx/qecbench/qecbench_main.c \
 *      target/release/libqecbench.a -o qecbench-host
 */

#define _GNU_SOURCE /* sched_setaffinity, sched_getcpu on Linux */

#ifdef __NuttX__
#include <nuttx/config.h>
#include <nuttx/irq.h>
#endif

#include <errno.h>
#include <inttypes.h>
#include <sched.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>
#include <time.h>
#include <unistd.h>

#include "qecbench.h"

static const char usage[] =
  "usage: qecbench <rep|surf> <d> <p_ppm> <n> <seed> [options]\n"
  "  rep: d in 2..=1024   surf: odd d in 3..=31\n"
  "  p_ppm in 0..=1000000, n >= 1, seed != 0\n"
  "  --warmup N  N untimed shots first (default 1000)\n"
  "  --dump      print every histogram bucket as CSV, for plotting\n"
  "  --cpu N     pin to CPU N\n"
  "  --fifo      SCHED_FIFO at the highest priority\n"
  "  --irqoff    mask interrupts on this CPU during the run (NuttX)\n";

struct opts
{
  const char *code;
  uint64_t d, p_ppm, n, seed, warmup;
  bool dump, fifo, irqoff;
  int cpu; /* -1: not pinned */
};

static int to_stdout(void *ctx, const char *text, size_t len)
{
  (void)ctx;
  return fwrite(text, 1, len, stdout) == len ? 0 : -1;
}

/* Called by the library if the decoder panics (a bug). */
void qecbench_panic(const char *msg, size_t len)
{
  fflush(stdout);
  fprintf(stderr, "%.*s\n", (int)len, msg);
  exit(3);
}

static bool number(const char *s, uint64_t *v)
{
  char *end;

  if (*s < '0' || *s > '9')
    {
      return false;
    }

  errno = 0;
  *v = strtoull(s, &end, 10);
  return errno == 0 && *end == '\0';
}

static int parse(int argc, char **argv, struct opts *o)
{
  const char *pos[5];
  int npos = 0;
  uint64_t v;
  int i;

  memset(o, 0, sizeof(*o));
  o->cpu = -1;
  o->warmup = qecbench_default_warmup();

  for (i = 1; i < argc; i++)
    {
      const char *a = argv[i];

      if (strcmp(a, "--warmup") == 0 && i + 1 < argc && number(argv[i + 1], &v))
        {
          o->warmup = v;
          i++;
        }
      else if (strcmp(a, "--cpu") == 0 && i + 1 < argc &&
               number(argv[i + 1], &v) && v < 1024)
        {
          o->cpu = (int)v;
          i++;
        }
      else if (strcmp(a, "--dump") == 0)
        {
          o->dump = true;
        }
      else if (strcmp(a, "--fifo") == 0)
        {
          o->fifo = true;
        }
      else if (strcmp(a, "--irqoff") == 0)
        {
          o->irqoff = true;
        }
      else if (a[0] == '-')
        {
          printf("qecbench: bad option: %s\n", a);
          return -1;
        }
      else if (npos < 5)
        {
          pos[npos++] = a;
        }
      else
        {
          printf("qecbench: too many arguments\n");
          return -1;
        }
    }

  if (npos != 5)
    {
      printf("qecbench: expected 5 arguments\n");
      return -1;
    }

  o->code = pos[0];
  if (!number(pos[1], &o->d) || !number(pos[2], &o->p_ppm) ||
      !number(pos[3], &o->n) || !number(pos[4], &o->seed) ||
      o->d > UINT32_MAX)
    {
      printf("qecbench: not a number\n");
      return -1;
    }

#ifndef __NuttX__
  if (o->irqoff)
    {
      printf("qecbench: --irqoff is for NuttX only\n");
      return -1;
    }
#endif

  return 0;
}

/* Print whether a tuning step worked; returns true if it did. */

static bool report(const char *what, int err)
{
  if (err == 0)
    {
      printf("qecbench: %s: ok\n", what);
      return true;
    }

  printf("qecbench: %s: FAILED (%s)\n", what, strerror(err));
  return false;
}

static int pin_to_cpu(int cpu)
{
#if defined(__NuttX__) && !defined(CONFIG_SMP)
  (void)cpu;
  return ENOSYS;
#elif defined(__APPLE__)
  (void)cpu;
  return ENOSYS;
#else
  cpu_set_t set;
  int tries;

  CPU_ZERO(&set);
  CPU_SET(cpu, &set);
  if (sched_setaffinity(0, sizeof(set), &set) != 0)
    {
      return errno;
    }

  /* Linux moves the thread at once. NuttX (13.1) only records the new mask:
   * a running task stays on its CPU until it next blocks, unless another
   * task happens to be waiting to run. So block (sleep 1 ms) until the
   * move has happened.
   */

  for (tries = 0; sched_getcpu() != cpu; tries++)
    {
      if (tries == 100)
        {
          return EAGAIN;
        }

      usleep(1000);
    }

  return 0;
#endif
}

static int set_fifo(int *prio)
{
  struct sched_param sp;

  *prio = sched_get_priority_max(SCHED_FIFO);
  sp.sched_priority = *prio;
  return sched_setscheduler(0, SCHED_FIFO, &sp) == 0 ? 0 : errno;
}

static int current_cpu(void)
{
#if defined(__NuttX__) && defined(CONFIG_SMP)
  return sched_getcpu();
#elif defined(__NuttX__) || defined(__APPLE__)
  return 0;
#else
  return sched_getcpu();
#endif
}

#ifndef __aarch64__
/* Non-ARM hosts have no counter the library can read: lend it this one. */

static uint64_t host_now(void)
{
  struct timespec ts;

  clock_gettime(CLOCK_MONOTONIC, &ts);
  return (uint64_t)ts.tv_sec * 1000000000u + (uint64_t)ts.tv_nsec;
}
#endif

int main(int argc, char **argv)
{
  struct utsname u;
  struct opts o;
  char config[64] = "";
  uint64_t fails = 0;
  uint64_t t0;
  uint64_t t1;
  int cpu0;
  int cpu1;
  int prio;
  int ret;

  if (parse(argc, argv, &o) != 0)
    {
      printf("%s", usage);
      return 2;
    }

#ifndef __aarch64__
  qecbench_set_clock(host_now, 1000000000u);
#endif

  /* -- environment ------------------------------------------------------ */

  if (uname(&u) == 0)
    {
      printf("qecbench: %s %s %s (%s)\n", u.sysname, u.release, u.version,
             u.machine);
    }

#ifdef __NuttX__
#  ifdef CONFIG_SCHED_TICKLESS
  printf("qecbench: tickless\n");
#  else
  printf("qecbench: tick every %d us\n", CONFIG_USEC_PER_TICK);
#  endif
#  ifdef CONFIG_SMP
  printf("qecbench: %d CPUs\n", CONFIG_SMP_NCPUS);
#  endif
#endif

  printf("qecbench: counter %" PRIu64 " Hz\n", qecbench_freq());

  /* -- tuning (pin first, so the rest happens on that CPU) -------------- */

  /* A step that fails stops the run: its results would be labelled with a
   * configuration it didn't have.
   */

  if (o.cpu >= 0)
    {
      if (!report("pin to CPU", pin_to_cpu(o.cpu)))
        {
          return 1;
        }

      snprintf(config + strlen(config), sizeof(config) - strlen(config),
               "%scpu=%d", config[0] ? " " : "", o.cpu);
    }

  if (o.fifo)
    {
      char what[32];

      ret = set_fifo(&prio);
      snprintf(what, sizeof(what), "SCHED_FIFO %d", prio);
      if (!report(what, ret))
        {
          return 1;
        }

      snprintf(config + strlen(config), sizeof(config) - strlen(config),
               "%sfifo", config[0] ? " " : "");
    }

  if (o.irqoff)
    {
      snprintf(config + strlen(config), sizeof(config) - strlen(config),
               "%sirqoff", config[0] ? " " : "");
    }

  printf("qecbench: config: %s\n", config[0] ? config : "default");
  fflush(stdout);

  /* -- the experiment ---------------------------------------------------- */

  cpu0 = current_cpu();

#ifdef __NuttX__
  irqstate_t flags = 0;

  if (o.irqoff)
    {
      flags = up_irq_save(); /* this CPU only: krust's core 1 */
    }
#endif

  t0 = qecbench_now();
  ret = qecbench_run(o.code, (uint32_t)o.d, o.p_ppm, o.n, o.seed, o.warmup,
                     &fails);
  t1 = qecbench_now();

#ifdef __NuttX__
  if (o.irqoff)
    {
      up_irq_restore(flags);
    }
#endif

  cpu1 = current_cpu();

  if (ret != QECBENCH_OK)
    {
      printf("qecbench: run failed (%d): %s\n", ret,
             ret == QECBENCH_ECODE ? "unknown code (rep or surf)" :
             ret == QECBENCH_ERANGE ? "argument out of range" :
             ret == QECBENCH_ECLOCK ? "no clock" : "error");
      printf("%s", usage);
      return 2;
    }

  /* -- results: the first lines match krust's `decode` output exactly --- */

  qecbench_report(to_stdout, NULL);
  printf("qecbench: ran on CPU %d (start) / %d (end)\n", cpu0, cpu1);
  printf("qecbench: whole run (warm-up, sampling, decoding) took %" PRIu64
         " ms\n", (t1 - t0) * 1000 / qecbench_freq());

  if (o.dump)
    {
      qecbench_dump(to_stdout, NULL);
    }

  fflush(stdout);
  return 0;
}
