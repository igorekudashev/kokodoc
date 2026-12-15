/* Contexts, error reporting, file streams, opening documents, undo history. */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include "kk.h"

#include <stdlib.h>
#include <string.h>

/* ---- errors ---- */

static __declspec(thread) char kk_error_text[1024];

const char *kk_last_error(void)
{
	return kk_error_text;
}

int kk_fail(fz_context *ctx)
{
	int code = fz_caught(ctx);
	fz_strlcpy(kk_error_text, fz_caught_message(ctx), sizeof kk_error_text);
	fz_ignore_error(ctx);
	return code ? code : 1;
}

/* ---- memory ---- */

void *kk_malloc(fz_context *ctx, size_t size)
{
	void *p = malloc(size ? size : 1);
	if (!p)
		fz_throw(ctx, FZ_ERROR_SYSTEM, "out of memory (%zu bytes)", size);
	return p;
}

void kk_free(void *p)
{
	free(p);
}

void kk_bytes_from_buffer(fz_context *ctx, kk_bytes *out, fz_buffer *buf)
{
	unsigned char *data;
	size_t len = fz_buffer_storage(ctx, buf, &data);
	out->data = kk_malloc(ctx, len);
	if (len)
		memcpy(out->data, data, len);
	out->len = len;
}

/* ---- memory of MuPDF itself: mimalloc, linked by the Rust crate of the same name ---- */

extern void *mi_malloc(size_t size);
extern void *mi_realloc(void *p, size_t size);
extern void mi_free(void *p);

static void *alloc_memory(void *user, size_t size) { (void)user; return mi_malloc(size); }
static void *realloc_memory(void *user, void *p, size_t size) { (void)user; return mi_realloc(p, size); }
static void free_memory(void *user, void *p) { (void)user; mi_free(p); }

static const fz_alloc_context kk_alloc_context = { NULL, alloc_memory, realloc_memory, free_memory };

/* ---- locks and contexts ---- */

static SRWLOCK kk_locks[FZ_LOCK_MAX];

/* Every context has its own glyph cache (see kk_clone_context), so that one needs no protection. */
static void kk_lock(void *user, int lock)
{
	(void)user;
	if (lock != FZ_LOCK_GLYPHCACHE)
		AcquireSRWLockExclusive(&kk_locks[lock]);
}

static void kk_unlock(void *user, int lock)
{
	(void)user;
	if (lock != FZ_LOCK_GLYPHCACHE)
		ReleaseSRWLockExclusive(&kk_locks[lock]);
}

static fz_locks_context kk_locks_context = { NULL, kk_lock, kk_unlock };

/* MuPDF prints warnings about damaged files to stderr; a GUI program has nowhere to show them. */
static void kk_quiet(void *user, const char *message)
{
	(void)user;
	if (getenv("KOKO_MUPDF_LOG"))
		fprintf(stderr, "mupdf: %s\n", message);
}

static fz_font *kk_font_from_match(fz_context *ctx, const char *name, const kk_font_match *m, int bold, int italic)
{
	fz_font *font = fz_new_font_from_file(ctx, name, m->path, m->index, 0);
	/* Ask for synthetic styles when the installed face lacks them. */
	if ((bold && !m->is_bold) || (italic && !m->is_italic))
	{
		fz_font_flags_t *flags = fz_font_flags(font);
		flags->fake_bold = bold && !m->is_bold;
		flags->fake_italic = italic && !m->is_italic;
	}
	return font;
}

static fz_font *kk_load_font(fz_context *ctx, const char *name, int bold, int italic, int exact)
{
	kk_font_match m = { 0 };
	if (!kkr_find_font(name, bold, italic, exact, &m))
		return NULL;
	return kk_font_from_match(ctx, name, &m, bold, italic);
}

static fz_font *kk_load_cjk_font(fz_context *ctx, const char *name, int ordering, int serif)
{
	kk_font_match m = { 0 };
	if (!kkr_find_cjk_font(name, ordering, serif, &m))
		return NULL;
	return fz_new_font_from_file(ctx, name, m.path, m.index, 0);
}

static fz_font *kk_load_fallback_font(fz_context *ctx, int script, int language, int serif, int bold, int italic)
{
	kk_font_match m = { 0 };
	if (!kkr_find_fallback_font(script, language, serif, bold, italic, &m))
		return NULL;
	return kk_font_from_match(ctx, NULL, &m, bold, italic);
}

fz_context *kk_new_context(size_t store_max)
{
	fz_context *ctx = fz_new_context(&kk_alloc_context, &kk_locks_context, store_max);
	if (!ctx)
		return NULL;
	fz_set_warning_callback(ctx, kk_quiet, NULL);
	fz_set_error_callback(ctx, kk_quiet, NULL);
	fz_install_load_system_font_funcs(ctx, kk_load_font, kk_load_cjk_font, kk_load_fallback_font);
	return ctx;
}

/* Private functions of draw-glyph.c. */
extern void fz_new_glyph_cache_context(fz_context *ctx);
extern void fz_drop_glyph_cache_context(fz_context *ctx);

/*
 * Context for another thread. It shares fonts, images and other resources, but gets a glyph cache of its
 * own: a shared one would make all threads wait for each other at every letter.
 * Calls must not overlap.
 */
fz_context *kk_clone_context(fz_context *ctx)
{
	fz_context *clone = fz_clone_context(ctx);
	if (!clone)
		return NULL;
	fz_drop_glyph_cache_context(clone);
	clone->glyph_cache = NULL;
	fz_try(clone)
		fz_new_glyph_cache_context(clone);
	fz_catch(clone)
	{
		fz_ignore_error(clone);
		fz_drop_context(clone);
		return NULL;
	}
	return clone;
}

void kk_drop_context(fz_context *ctx)
{
	fz_drop_context(ctx);
}

/* Frees cached fonts, images and glyphs until at most `percent` of the store is used. */
void kk_shrink_store(fz_context *ctx, unsigned int percent)
{
	fz_shrink_store(ctx, percent);
}

/* ---- file stream ---- */

#define KK_FILE_BUFFER 65536

/* A file, optionally continued by bytes that exist only in memory (unsaved changes of a document). */
typedef struct
{
	HANDLE file;
	int64_t file_len; /* bytes taken from the file; the tail follows */
	fz_buffer *tail;
	int64_t offset; /* position right after the current window */
	unsigned char *window; /* start of the data between which rp and wp move */
	unsigned char buffer[KK_FILE_BUFFER];
} kk_file;

static int kk_file_next(fz_context *ctx, fz_stream *stm, size_t max)
{
	kk_file *f = stm->state;
	size_t got = 0;

	(void)max;
	if (f->offset < f->file_len)
	{
		int64_t left = f->file_len - f->offset;
		OVERLAPPED at = { 0 };
		DWORD read = 0;
		at.Offset = (DWORD)(f->offset & 0xffffffff);
		at.OffsetHigh = (DWORD)(f->offset >> 32);
		if (!ReadFile(f->file, f->buffer, left < KK_FILE_BUFFER ? (DWORD)left : KK_FILE_BUFFER, &read, &at))
		{
			DWORD code = GetLastError();
			if (code != ERROR_HANDLE_EOF)
				fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot read file (Windows error %lu)", code);
			read = 0;
		}
		f->window = f->buffer;
		got = read;
	}
	else if (f->tail)
	{
		unsigned char *data;
		int64_t len = (int64_t)fz_buffer_storage(ctx, f->tail, &data);
		int64_t start = f->offset - f->file_len;
		if (start < len)
		{
			f->window = data + start;
			got = (size_t)(len - start);
		}
	}
	f->offset += got;
	stm->rp = f->window;
	stm->wp = f->window + got;
	stm->pos = f->offset;
	return got == 0 ? EOF : *stm->rp++;
}

static void kk_file_seek(fz_context *ctx, fz_stream *stm, int64_t offset, int whence)
{
	kk_file *f = stm->state;
	if (whence == SEEK_END)
		offset += f->file_len + (f->tail ? (int64_t)fz_buffer_storage(ctx, f->tail, NULL) : 0);
	else if (whence == SEEK_CUR)
		offset += stm->pos - (stm->wp - stm->rp);
	if (offset < 0)
		offset = 0;

	/* Many PDF objects are read close to each other: stay inside the window when possible. */
	if (stm->wp > f->window && offset <= f->offset && offset >= f->offset - (stm->wp - f->window))
	{
		stm->rp = stm->wp - (f->offset - offset);
		stm->pos = f->offset;
		return;
	}
	f->offset = offset;
	stm->pos = offset;
	stm->rp = f->window;
	stm->wp = f->window;
}

static void kk_file_drop(fz_context *ctx, void *state)
{
	kk_file *f = state;
	CloseHandle(f->file);
	fz_drop_buffer(ctx, f->tail);
	fz_free(ctx, f);
}

/* Full sharing: the same file is appended to on save and replaced on "save as". */
static fz_stream *kk_open_file_stream(fz_context *ctx, const wchar_t *path, int64_t file_len, fz_buffer *tail)
{
	LARGE_INTEGER size;
	kk_file *f;
	fz_stream *stm;
	HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
		NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
	if (file == INVALID_HANDLE_VALUE)
		fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot open file (Windows error %lu)", GetLastError());
	f = GetFileSizeEx(file, &size) ? fz_malloc_no_throw(ctx, sizeof *f) : NULL;
	if (!f)
	{
		CloseHandle(file);
		fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot read file");
	}
	f->file = file;
	f->file_len = tail && file_len < size.QuadPart ? file_len : size.QuadPart;
	f->tail = fz_keep_buffer(ctx, tail);
	f->offset = 0;
	f->window = f->buffer;
	stm = fz_new_stream(ctx, f, kk_file_next, kk_file_drop); /* drops the state when it fails */
	stm->rp = stm->wp = f->window;
	stm->seek = kk_file_seek;
	return stm;
}

/* ---- documents ---- */

/*
 * Opens a file. With `tail` the document consists of the first `file_len` bytes of the file followed by
 * `tail`: that is how a second, independent copy of a document with unsaved changes is made.
 */
int kk_open(fz_context *ctx, const wchar_t *path, int64_t file_len, const uint8_t *tail, size_t tail_len, pdf_document **out)
{
	fz_stream *stm = NULL;
	fz_buffer *buf = NULL;
	fz_var(stm);
	fz_var(buf);
	fz_try(ctx)
	{
		if (tail_len)
			buf = fz_new_buffer_from_copied_data(ctx, tail, tail_len);
		stm = kk_open_file_stream(ctx, path, file_len, buf);
		*out = pdf_open_document_with_stream(ctx, stm);
	}
	fz_always(ctx)
	{
		fz_drop_stream(ctx, stm);
		fz_drop_buffer(ctx, buf);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

int kk_open_memory(fz_context *ctx, const uint8_t *data, size_t len, pdf_document **out)
{
	fz_buffer *buf = NULL;
	fz_stream *stm = NULL;
	fz_var(buf);
	fz_var(stm);
	fz_try(ctx)
	{
		buf = fz_new_buffer_from_copied_data(ctx, data, len);
		stm = fz_open_buffer(ctx, buf);
		*out = pdf_open_document_with_stream(ctx, stm);
	}
	fz_always(ctx)
	{
		fz_drop_stream(ctx, stm);
		fz_drop_buffer(ctx, buf);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

int kk_create(fz_context *ctx, pdf_document **out)
{
	KK_RUN(ctx, *out = pdf_create_document(ctx));
}

void kk_drop_document(fz_context *ctx, pdf_document *doc)
{
	pdf_drop_document(ctx, doc);
}

/* Drops parsed objects that nobody uses; they are read again when needed. */
void kk_minimize(fz_context *ctx, pdf_document *doc)
{
	fz_try(ctx)
		pdf_minimize_document(ctx, doc);
	fz_catch(ctx)
		kk_fail(ctx);
}

int kk_needs_password(fz_context *ctx, pdf_document *doc)
{
	int needed = 1;
	fz_try(ctx)
		needed = pdf_needs_password(ctx, doc);
	fz_catch(ctx)
		kk_fail(ctx);
	return needed;
}

int kk_authenticate(fz_context *ctx, pdf_document *doc, const char *password)
{
	int ok = 0;
	fz_try(ctx)
		ok = pdf_authenticate_password(ctx, doc, password);
	fz_catch(ctx)
		kk_fail(ctx);
	return ok;
}

typedef struct
{
	int version; /* 17 = PDF 1.7 */
	int was_repaired;
	int can_save_incrementally;
	int is_encrypted;
	int object_count;
	int64_t file_size;
} kk_doc_info;

int kk_document_info(fz_context *ctx, pdf_document *doc, kk_doc_info *out)
{
	fz_try(ctx)
	{
		memset(out, 0, sizeof *out);
		out->version = pdf_version(ctx, doc);
		out->was_repaired = pdf_was_repaired(ctx, doc);
		out->can_save_incrementally = doc->file != NULL && doc->bias == 0 && pdf_can_be_saved_incrementally(ctx, doc);
		out->is_encrypted = doc->crypt != NULL;
		out->object_count = pdf_xref_len(ctx, doc);
		out->file_size = doc->file_size;
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- saving ---- */

/* ---- undo journal ---- */

int kk_enable_journal(fz_context *ctx, pdf_document *doc)
{
	KK_RUN(ctx, pdf_enable_journal(ctx, doc));
}

int kk_begin_operation(fz_context *ctx, pdf_document *doc, const char *title)
{
	KK_RUN(ctx, pdf_begin_operation(ctx, doc, title));
}

int kk_end_operation(fz_context *ctx, pdf_document *doc)
{
	KK_RUN(ctx, pdf_end_operation(ctx, doc));
}

int kk_abandon_operation(fz_context *ctx, pdf_document *doc)
{
	KK_RUN(ctx, pdf_abandon_operation(ctx, doc));
}

int kk_undo(fz_context *ctx, pdf_document *doc)
{
	KK_RUN(ctx, pdf_undo(ctx, doc));
}

int kk_redo(fz_context *ctx, pdf_document *doc)
{
	KK_RUN(ctx, pdf_redo(ctx, doc));
}

int kk_undo_state(fz_context *ctx, pdf_document *doc, int *position, int *steps)
{
	KK_RUN(ctx, *position = pdf_undoredo_state(ctx, doc, steps));
}
