/* fast-anything: a monotonic clock in nanoseconds, and the output files, for the profiler and the recorder. */
#include <stdio.h>
#include <stdlib.h>
#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
static long long fa_now(void) {
    static LARGE_INTEGER freq;
    LARGE_INTEGER c;
    if (!freq.QuadPart) QueryPerformanceFrequency(&freq);
    QueryPerformanceCounter(&c);
    return (long long) ((double) c.QuadPart * 1e9 / (double) freq.QuadPart);
}
#else
#include <time.h>
static long long fa_now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long) ts.tv_sec * 1000000000LL + ts.tv_nsec;
}
#endif

/* The file named by an environment variable, opened for writing (NULL if the variable isn't set or
 * the file can't be created). On Windows the name and the path stay UTF-16: getenv and fopen use the
 * ANSI code page, which turns a project folder with other characters into one that doesn't exist. */
static FILE *fa_open_out(const char *var) {
#ifdef _WIN32
    wchar_t name[64];
    size_t n = 0;
    for (; var[n] && n < 63; n++) name[n] = (wchar_t) var[n];
    name[n] = 0;
    const wchar_t *path = _wgetenv(name);
    return path ? _wfopen(path, L"wb") : NULL;
#else
    const char *path = getenv(var);
    return path ? fopen(path, "wb") : NULL;
#endif
}
