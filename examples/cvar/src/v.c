// CPU ごとに規約が違う部分 (可変長引数、va_list、関数ポインタ、setjmp、構造体渡し) を試す
#include <fcntl.h>
#include <fenv.h>
#include <setjmp.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

struct small { int a; double b; };
struct big { long v[5]; };

static int vf(char *b, size_t n, const char *f, va_list ap) { return vsnprintf(b, n, f, ap); }
int fmt(char *b, size_t n, const char *f, ...) {
  va_list a; va_start(a, f); int r = vf(b, n, f, a); va_end(a); return r;
}
double sum(int n, ...) {
  va_list a, c; va_start(a, n); va_copy(c, a);
  double s = 0;
  for (int i = 0; i < n; i++) { s += va_arg(a, int); s += va_arg(a, double); struct small x = va_arg(a, struct small); s += x.a * x.b; struct big y = va_arg(a, struct big); s += y.v[4]; }
  s += va_arg(c, int); va_end(a); va_end(c); return s;
}
struct big mk(struct small s, struct big b) { b.v[0] += s.a; return b; }
static int cb(void *ctx, int v) { *(long *)ctx += v; return -v; }
extern int rust_cb(int (*f)(void *, int), void *ctx, signed char c, unsigned short u);

int c_test(char *out, size_t n) {
  int (*p)(char *, size_t, const char *, ...) = fmt, (*q)(char *, size_t, const char *, ...) = snprintf;
  char a[200], b[200];
  p(a, 200, "%d %s %.3f %c %ld %x %*d|%lld", -5, "str", 3.25, 'z', 1L << 40, 255u, 6, 42, -1LL);
  q(b, 200, "%d %s %.3f %c %ld %x %*d|%lld", -5, "str", 3.25, 'z', 1L << 40, 255u, 6, 42, -1LL);
  if (strcmp(a, b) || strcmp(a, "-5 str 3.250 z 1099511627776 ff     42|-1")) return 1;
  struct small s = {2, 1.5}; struct big g = {{1, 2, 3, 4, 5}};
  if (sum(2, 1, 0.5, s, g, 2, 0.25, s, g) != 1 + .5 + 3 + 5 + 2 + .25 + 3 + 5 + 1) return 2;
  if (mk(s, g).v[0] != 3) return 3;
  int x; char w[8]; if (sscanf("17 abc", "%d %7s", &x, w) != 2 || x != 17 || strcmp(w, "abc")) return 4;
  jmp_buf j; volatile int k = 0; if (!setjmp(j)) { k = 7; longjmp(j, 1); } if (k != 7) return 5;
  int fd = open("/tmp/rjar-c", O_CREAT | O_RDWR | O_TRUNC | O_NOFOLLOW, 0640); struct stat st;
  if (fd < 0 || dprintf(fd, "%s", "hello") != 5 || fstat(fd, &st) || st.st_size != 5 || (st.st_mode & 0777) != 0640) return 6;
  if (fcntl(fd, F_SETFL, O_APPEND) || !(fcntl(fd, F_GETFL) & O_APPEND)) return 7;
  close(fd); unlink("/tmp/rjar-c");
  if (open("/dev/null", O_RDONLY | O_DIRECTORY) >= 0) return 8;
  fesetround(FE_UPWARD); if (fegetround() != FE_UPWARD) return 9; fesetround(FE_TONEAREST);
  long c = 0; if (rust_cb(cb, &c, -3, 65535) != -9 || c != 9) return 10;
  return snprintf(out, n, "C からの挨拶 %d", 1) < 0;
}
