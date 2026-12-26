/* rjar host shim: ゲストABI (LP64 little-endian, asm-generic Linux + musl) を
 * ホストの musl ABI に合わせる薄い層。変換器が IR 中の関数名を __rjar_* に差し替える。 */
#define _GNU_SOURCE
#include <err.h>
#include <errno.h>
#include <fcntl.h>
#include <fenv.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <syslog.h>
#include <unistd.h>

void __rjar_spin_hint(void) {
#if defined(__x86_64__)
  __builtin_ia32_pause();
#elif defined(__aarch64__)
  __asm__ volatile("isb");
#endif
}

int __rjar_unwind_reg(int i) { return i ? __builtin_eh_return_data_regno(1) : __builtin_eh_return_data_regno(0); }

/* ---- open 系フラグ (aarch64 だけ値が違う) ---- */
#define G_DIRECT 0x4000
#define G_LARGEFILE 0x8000
#define G_DIRECTORY 0x10000
#define G_NOFOLLOW 0x20000
#define G_MASK (G_DIRECT | G_LARGEFILE | G_DIRECTORY | G_NOFOLLOW)
#define H_DIRECTORY (O_DIRECTORY)
static int fl_g2h(int f) {
  int r = f & ~G_MASK;
  if (f & G_DIRECT) r |= O_DIRECT;
  if (f & G_LARGEFILE) r |= O_LARGEFILE;
  if (f & G_DIRECTORY) r |= H_DIRECTORY;
  if (f & G_NOFOLLOW) r |= O_NOFOLLOW;
  return r;
}
static int fl_h2g(int f) {
  int r = f & ~(O_DIRECT | O_LARGEFILE | H_DIRECTORY | O_NOFOLLOW);
  if (f & O_DIRECT) r |= G_DIRECT;
  if (f & O_LARGEFILE) r |= G_LARGEFILE;
  if (f & H_DIRECTORY) r |= G_DIRECTORY;
  if (f & O_NOFOLLOW) r |= G_NOFOLLOW;
  return r;
}
static mode_t need_mode(int f) { return (f & O_CREAT) || (f & 020000000); }

/* ---- 可変長引数 ----
 * guest は「8バイト刻みで並んだ領域へのポインタ」1本で渡してくる。どちらのホストの va_list も
 * 「レジスタ分を使い切った状態」にすれば、同じ並びの領域をそのまま読める。 */
static void host_va(va_list *ap, void *g) {
#if defined(__x86_64__)
  struct { unsigned gp, fp; void *stack, *regs; } v = {48, 176, g, 0};
#elif defined(__aarch64__)
  struct { void *stack, *gr, *vr; int gro, vro; } v = {g, 0, 0, 0, 0};
#endif
  _Static_assert(sizeof v == sizeof(va_list), "va_list");
  __builtin_memcpy(ap, &v, sizeof v);
}
typedef long *gva;
#define VA va_list ap; host_va(&ap, g)
#define PAIR(ret, name, params, call) \
  ret __rjar_##name params { VA; return v##call; } \
  ret __rjar_v##name params { VA; return v##call; }
PAIR(int, printf, (const char *f, gva g), printf(f, ap))
PAIR(int, fprintf, (FILE *s, const char *f, gva g), fprintf(s, f, ap))
PAIR(int, sprintf, (char *b, const char *f, gva g), sprintf(b, f, ap))
PAIR(int, snprintf, (char *b, size_t n, const char *f, gva g), snprintf(b, n, f, ap))
PAIR(int, dprintf, (int d, const char *f, gva g), dprintf(d, f, ap))
PAIR(int, asprintf, (char **b, const char *f, gva g), asprintf(b, f, ap))
PAIR(int, scanf, (const char *f, gva g), scanf(f, ap))
PAIR(int, fscanf, (FILE *s, const char *f, gva g), fscanf(s, f, ap))
PAIR(int, sscanf, (const char *b, const char *f, gva g), sscanf(b, f, ap))
PAIR(void, syslog, (int p, const char *f, gva g), syslog(p, f, ap))
void __rjar_err(int c, const char *f, gva g) { VA; verr(c, f, ap); }
void __rjar_errx(int c, const char *f, gva g) { VA; verrx(c, f, ap); }
void __rjar_warn(const char *f, gva g) { VA; vwarn(f, ap); }
void __rjar_warnx(const char *f, gva g) { VA; vwarnx(f, ap); }

int __rjar_open(const char *p, int f, gva g) { return open(p, fl_g2h(f), need_mode(f) ? (mode_t)g[0] : 0); }
int __rjar_openat(int d, const char *p, int f, gva g) { return openat(d, p, fl_g2h(f), need_mode(f) ? (mode_t)g[0] : 0); }
int __rjar_fcntl(int fd, int cmd, gva g) {
  /* 引数を取らないコマンドでは g[0] は読んでよいが意味のない値 */
  if (cmd == F_SETFL) return fcntl(fd, cmd, fl_g2h((int)g[0]));
  int r = fcntl(fd, cmd, g[0]);
  return cmd == F_GETFL && r >= 0 ? fl_h2g(r) : r;
}
int __rjar_ioctl(int fd, int req, gva g) { return ioctl(fd, (unsigned)req, g[0]); }
/* 固定個を読むものは、呼び出し側のバッファが短くても安全なよう変換器が6個分を確保する */
int __rjar_prctl(int op, gva g) { return prctl(op, g[0], g[1], g[2], g[3]); }
void *__rjar_mremap(void *p, size_t o, size_t n, int f, gva g) { return mremap(p, o, n, f, (void *)g[0]); }
sem_t *__rjar_sem_open(const char *n, int f, gva g) { return f & O_CREAT ? sem_open(n, f, (mode_t)g[0], (unsigned)g[1]) : sem_open(n, f); }
static char **execargs(const char *a, gva g) {
  int n = 0;
  while (a && g[n]) n++;
  char **v = malloc(sizeof *v * (n + 2));
  if (!v) return 0;
  v[0] = (char *)a;
  for (int i = 0; i <= n; i++) v[i + 1] = a ? (char *)g[i] : 0;
  return v;
}
int __rjar_execl(const char *p, const char *a, gva g) { char **v = execargs(a, g); return v ? execv(p, v) : -1; }
int __rjar_execlp(const char *p, const char *a, gva g) { char **v = execargs(a, g); return v ? execvp(p, v) : -1; }

/* ---- glibc では guest (musl) より構造体の宣言サイズが大きいことがある。使う部分だけ写す ---- */
int __rjar_pthread_attr_init(void *g) { pthread_attr_t a; int r = pthread_attr_init(&a); if (!r) memcpy(g, &a, 56); return r; }
int __rjar_pthread_getattr_np(pthread_t t, void *g) { pthread_attr_t a; int r = pthread_getattr_np(t, &a); if (!r) memcpy(g, &a, 56); return r; }
int __rjar_pthread_mutex_init(void *g, const pthread_mutexattr_t *t) {
  pthread_mutex_t m; pthread_mutexattr_t a;
  memset(&a, 0, sizeof a);
  if (t) memcpy(&a, t, 4);
  int r = pthread_mutex_init(&m, t ? &a : 0);
  if (!r) memcpy(g, &m, 40);
  return r;
}

/* ---- 浮動小数点環境 (値の割り当てが CPU ごとに違う) ---- */
static const int rnd[4] = {FE_TONEAREST, FE_TOWARDZERO, FE_DOWNWARD, FE_UPWARD};
int __rjar_fegetround(void) { int r = fegetround(); for (int i = 0; i < 4; i++) if (rnd[i] == r) return i; return -1; }
int __rjar_fesetround(int r) { return r < 0 || r > 3 ? -1 : fesetround(rnd[r]); }
static const int exc[5] = {FE_INEXACT, FE_UNDERFLOW, FE_OVERFLOW, FE_DIVBYZERO, FE_INVALID};
static int ex_g2h(int g) { int h = 0; for (int i = 0; i < 5; i++) if (g >> i & 1) h |= exc[i]; return h; }
int __rjar_feclearexcept(int e) { return feclearexcept(ex_g2h(e)); }
int __rjar_feraiseexcept(int e) { return feraiseexcept(ex_g2h(e)); }
int __rjar_fetestexcept(int e) { int h = fetestexcept(ex_g2h(e)), g = 0; for (int i = 0; i < 5; i++) if (h & exc[i]) g |= 1 << i; return g; }

/* ---- struct stat ---- */
struct g_stat {
  unsigned long st_dev, st_ino;
  unsigned st_mode, st_nlink, st_uid, st_gid;
  unsigned long st_rdev, pad1;
  long st_size;
  int st_blksize, pad2;
  long st_blocks;
  struct timespec st_atim, st_mtim, st_ctim;
  unsigned unused[2];
};
_Static_assert(sizeof(struct g_stat) == 128, "guest stat");
static int conv(int r, const struct stat *s, struct g_stat *g) {
  if (r) return r;
  *g = (struct g_stat){.st_dev = s->st_dev, .st_ino = s->st_ino, .st_mode = s->st_mode,
    .st_nlink = s->st_nlink, .st_uid = s->st_uid, .st_gid = s->st_gid, .st_rdev = s->st_rdev,
    .st_size = s->st_size, .st_blksize = s->st_blksize, .st_blocks = s->st_blocks,
    .st_atim = s->st_atim, .st_mtim = s->st_mtim, .st_ctim = s->st_ctim};
  return 0;
}
int __rjar_stat(const char *p, struct g_stat *g) { struct stat s; return conv(stat(p, &s), &s, g); }
int __rjar_lstat(const char *p, struct g_stat *g) { struct stat s; return conv(lstat(p, &s), &s, g); }
int __rjar_fstat(int f, struct g_stat *g) { struct stat s; return conv(fstat(f, &s), &s, g); }
int __rjar_fstatat(int d, const char *p, struct g_stat *g, int f) { struct stat s; return conv(fstatat(d, p, &s, f), &s, g); }

/* ---- epoll_event (x86_64 だけ packed) ---- */
struct g_ev { unsigned events; unsigned pad; unsigned long data; };
int __rjar_epoll_ctl(int e, int op, int fd, struct g_ev *g) {
  struct epoll_event h;
  if (g) { h.events = g->events; h.data.u64 = g->data; }
  return epoll_ctl(e, op, fd, g ? &h : 0);
}
static int ep(int e, struct g_ev *g, int n, int t, const sigset_t *s) {
  struct epoll_event st[64], *h = st;
  if (n > 64 && !(h = malloc(sizeof *h * n))) { errno = ENOMEM; return -1; }
  int r = epoll_pwait(e, h, n, t, s);
  for (int i = 0; i < r; i++) g[i] = (struct g_ev){h[i].events, 0, h[i].data.u64};
  if (h != st) { int er = errno; free(h); errno = er; }
  return r;
}
int __rjar_epoll_wait(int e, struct g_ev *g, int n, int t) { return ep(e, g, n, t, 0); }
int __rjar_epoll_pwait(int e, struct g_ev *g, int n, int t, const sigset_t *s) { return ep(e, g, n, t, s); }

/* ---- 生の syscall(2): 番号だけ変換する ---- */
#if defined(__x86_64__)
static const short tbl[] = {
#include "syscalls_x86_64.inc"
};
#endif
long __rjar_syscall(long n, gva v) {
  /* 引数の中身が CPU 依存なものは libc 経由の変換に回す (番号は guest 側のもの) */
  switch (n) {
  case 21: return __rjar_epoll_ctl(v[0], v[1], v[2], (void *)v[3]);
  case 22: return __rjar_epoll_pwait(v[0], (void *)v[1], v[2], v[3], (void *)v[4]);
  case 25: return __rjar_fcntl(v[0], v[1], v + 2);
  case 56: return openat(v[0], (char *)v[1], fl_g2h(v[2]), (mode_t)v[3]);
  case 79: return __rjar_fstatat(v[0], (char *)v[1], (void *)v[2], v[3]);
  case 80: return __rjar_fstat(v[0], (void *)v[1]);
  case 134: errno = ENOSYS; return -1; /* rt_sigaction: カーネル側の構造体が違う */
  }
#if defined(__x86_64__)
  if (n == 220) return syscall(SYS_clone, v[0], v[1], v[2], v[4], v[3]);
  if (n < 0 || n >= (long)(sizeof tbl / sizeof *tbl) || !tbl[n]) { errno = ENOSYS; return -1; }
  n = tbl[n] - 1;
#endif
  return syscall(n, v[0], v[1], v[2], v[3], v[4], v[5]);
}
