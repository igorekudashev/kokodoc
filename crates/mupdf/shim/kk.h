/*
 * C shim between MuPDF and Rust.
 *
 * MuPDF reports errors with setjmp/longjmp, which must never cross Rust frames. Every function here
 * therefore catches MuPDF exceptions itself and returns 0 on success or a non-zero error code; the
 * message is available from kk_last_error() on the same thread.
 *
 * Naming: kk_* functions are called from Rust (see src/ffi.rs), kkr_* functions are implemented in Rust.
 */
#ifndef KK_H
#define KK_H

#include "mupdf/fitz.h"
#include "mupdf/pdf.h"

#include <stdint.h>

#define KK_OK 0

/* Stores the caught error for kk_last_error() and returns a non-zero code. Call only inside fz_catch. */
int kk_fail(fz_context *ctx);

/* Evaluates an expression inside fz_try and returns from the enclosing function. */
#define KK_RUN(ctx, body) \
	do { \
		fz_try(ctx) { body; } \
		fz_catch(ctx) return kk_fail(ctx); \
		return KK_OK; \
	} while (0)

/* A heap block handed over to Rust; release with kk_free(). */
typedef struct
{
	uint8_t *data;
	size_t len;
} kk_bytes;

/* Copies a MuPDF buffer into a kk_bytes. Throws on out of memory. */
void kk_bytes_from_buffer(fz_context *ctx, kk_bytes *out, fz_buffer *buf);

/* Plain malloc that throws a MuPDF exception on failure. */
void *kk_malloc(fz_context *ctx, size_t size);

/* System font lookup implemented in Rust (src/sysfont.rs). Returns 1 and fills path/index when found. */
typedef struct
{
	char path[1024]; /* UTF-8 */
	int index; /* face index inside a collection */
	int is_bold;
	int is_italic;
} kk_font_match;

extern int kkr_find_font(const char *name, int bold, int italic, int exact, kk_font_match *out);
extern int kkr_find_cjk_font(const char *name, int ordering, int serif, kk_font_match *out);
extern int kkr_find_fallback_font(int script, int language, int serif, int bold, int italic, kk_font_match *out);

#endif
