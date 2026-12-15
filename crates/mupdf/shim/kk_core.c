/* Contexts, error reporting, file streams, opening documents, undo history. */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include "kk.h"
#include "kk_pages.h"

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
	if (getenv("KOKODOC_MUPDF_LOG"))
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

/* Attached files start here: far behind the end of any real file. */
#define KK_ATTACHED ((int64_t)1 << 44)

/* Part of the byte range a document reads from. */
typedef struct
{
	HANDLE file; /* INVALID_HANDLE_VALUE for a part in memory */
	fz_buffer *memory;
	int64_t start, len;
} kk_segment;

/*
 * What MuPDF sees as one file can consist of several parts: the file itself, unsaved changes right behind
 * it, and other PDF files whose pages were inserted. The contents of inserted files stay where they are
 * until the document is saved, so joining files of many gigabytes takes neither time nor memory.
 */
typedef struct
{
	kk_segment *segments;
	int count;
	int64_t end; /* of the file and the changes, without attached files */
	int64_t offset; /* position right after the current window */
	unsigned char *window; /* start of the data between which rp and wp move */
	unsigned char buffer[KK_FILE_BUFFER];
} kk_file;

static int kk_file_next(fz_context *ctx, fz_stream *stm, size_t max)
{
	kk_file *f = stm->state;
	size_t got = 0;
	int i;

	(void)max;
	for (i = 0; i < f->count; i++)
	{
		kk_segment *s = &f->segments[i];
		int64_t at = f->offset - s->start;
		if (at < 0 || at >= s->len)
			continue;
		if (s->memory)
		{
			unsigned char *data;
			fz_buffer_storage(ctx, s->memory, &data);
			f->window = data + at;
			got = (size_t)(s->len - at);
		}
		else
		{
			OVERLAPPED where = { 0 };
			DWORD read = 0;
			where.Offset = (DWORD)(at & 0xffffffff);
			where.OffsetHigh = (DWORD)(at >> 32);
			if (!ReadFile(s->file, f->buffer, s->len - at < KK_FILE_BUFFER ? (DWORD)(s->len - at) : KK_FILE_BUFFER, &read, &where))
			{
				DWORD code = GetLastError();
				if (code != ERROR_HANDLE_EOF)
					fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot read file (Windows error %lu)", code);
				read = 0;
			}
			f->window = f->buffer;
			got = read;
		}
		break;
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
	(void)ctx;
	if (whence == SEEK_END)
		offset += f->end;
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
	int i;
	for (i = 0; i < f->count; i++)
	{
		if (f->segments[i].file != INVALID_HANDLE_VALUE)
			CloseHandle(f->segments[i].file);
		fz_drop_buffer(ctx, f->segments[i].memory);
	}
	free(f->segments);
	fz_free(ctx, f);
}

/* Full sharing: the same file is appended to on save and replaced on "save as". */
#define KK_SHARE_ALL (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)

/* Adds a part at `start`. Takes a file (up to `limit` bytes, or all of it if negative) or a buffer. */
static void kk_add_segment(fz_context *ctx, kk_file *f, const wchar_t *path, DWORD share, int64_t limit, fz_buffer *memory, int64_t start)
{
	kk_segment s = { INVALID_HANDLE_VALUE, NULL, start, 0 };
	kk_segment *list;
	if (memory)
		s.len = (int64_t)fz_buffer_storage(ctx, memory, NULL);
	else
	{
		LARGE_INTEGER size;
		s.file = CreateFileW(path, GENERIC_READ, share, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
		if (s.file == INVALID_HANDLE_VALUE)
			fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot open file (Windows error %lu)", GetLastError());
		if (!GetFileSizeEx(s.file, &size))
			size.QuadPart = 0;
		s.len = limit >= 0 && limit < size.QuadPart ? limit : size.QuadPart;
	}
	list = realloc(f->segments, (f->count + 1) * sizeof *list);
	if (!list)
	{
		if (s.file != INVALID_HANDLE_VALUE)
			CloseHandle(s.file);
		fz_throw(ctx, FZ_ERROR_SYSTEM, "out of memory");
	}
	s.memory = fz_keep_buffer(ctx, memory);
	f->segments = list;
	f->segments[f->count++] = s;
	if (start < KK_ATTACHED)
		f->end = start + s.len;
}

/*
 * The beginning is a file (its first `file_len` bytes, or all if negative) or the buffer `head`; another
 * buffer or file can continue it.
 */
static fz_stream *kk_open_parts(fz_context *ctx, const wchar_t *path, int64_t file_len, fz_buffer *head, fz_buffer *tail, const wchar_t *tail_path)
{
	kk_file *f = fz_malloc_struct(ctx, kk_file);
	fz_stream *stm;
	fz_try(ctx)
	{
		f->window = f->buffer;
		kk_add_segment(ctx, f, path, KK_SHARE_ALL, file_len, head, 0);
		if (tail || tail_path)
			kk_add_segment(ctx, f, tail_path, KK_SHARE_ALL, -1, tail, f->end);
	}
	fz_catch(ctx)
	{
		kk_file_drop(ctx, f);
		fz_rethrow(ctx);
	}
	stm = fz_new_stream(ctx, f, kk_file_next, kk_file_drop); /* drops the state when it fails */
	stm->rp = stm->wp = f->window;
	stm->seek = kk_file_seek;
	return stm;
}

static kk_file *kk_parts(pdf_document *doc)
{
	return doc->file && doc->file->next == kk_file_next ? doc->file->state : NULL;
}

/* Length of the longest file the document reads from; used by patches.rs. */
int64_t kk_readable_length(pdf_document *doc)
{
	kk_file *f = kk_parts(doc);
	int64_t longest = doc->file_size;
	int i;
	for (i = 0; f && i < f->count; i++)
		longest = fz_maxi64(longest, f->segments[i].len);
	return longest;
}

int64_t kk_own_length(pdf_document *doc)
{
	kk_file *f = kk_parts(doc);
	return f && f->count > 0 && !f->segments[0].memory ? f->segments[0].len : 0;
}

/*
 * Makes another file readable through the document. Returns the offset its first byte appears at, or 0 when
 * this document cannot refer to other files (it is encrypted). With `lock` no other program can change the
 * file as long as the document needs it.
 */
int kk_attach_file(fz_context *ctx, pdf_document *doc, const wchar_t *path, int lock, int64_t *base)
{
	*base = 0;
	fz_try(ctx)
	{
		kk_file *f = kk_parts(doc);
		if (f && !doc->crypt)
		{
			int64_t start = KK_ATTACHED;
			int i;
			for (i = 0; i < f->count; i++)
				if (f->segments[i].start >= KK_ATTACHED)
					start = fz_maxi64(start, f->segments[i].start + KK_ATTACHED);
			kk_add_segment(ctx, f, path, lock ? KK_SHARE_ALL & ~FILE_SHARE_WRITE : KK_SHARE_ALL, -1, NULL, start);
			*base = start;
		}
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* Whether contents of other files are still referred to. */
int kk_has_attached_files(fz_context *ctx, pdf_document *doc)
{
	kk_file *f = kk_parts(doc);
	(void)ctx;
	return f && f->count > 0 && f->segments[f->count - 1].start >= KK_ATTACHED;
}

/*
 * After saving, the contents of inserted pages are part of the document's own file. Reads them from there
 * from now on and closes the files they came from. `saved` is the same file, opened again.
 */
int kk_release_attached_files(fz_context *ctx, pdf_document *doc, pdf_document *saved)
{
	fz_try(ctx)
	{
		kk_file *f = kk_parts(doc);
		pdf_xref *top = &doc->xref_sections[0];
		int num, in_use = 0;
		if (!f || doc->num_incremental_sections == 0)
			fz_throw(ctx, FZ_ERROR_ARGUMENT, "nothing is attached");
		for (num = 1; num < top->num_objects; num++)
		{
			pdf_xref_entry *entry = &top->subsec->table[num];
			pdf_xref_entry *on_disk = NULL;
			if (entry->stm_ofs < KK_ATTACHED || entry->stm_buf)
				continue;
			if (entry->type == 'n' && pdf_object_exists(ctx, saved, num))
				on_disk = pdf_cache_object(ctx, saved, num);
			/* Saving may have compressed the contents: then the object in memory does not describe them. */
			if (on_disk && on_disk->stm_ofs > 0 &&
				!pdf_objcmp(ctx, pdf_dict_get(ctx, entry->obj, PDF_NAME(Filter)), pdf_dict_get(ctx, on_disk->obj, PDF_NAME(Filter))) &&
				pdf_dict_get_int64(ctx, entry->obj, PDF_NAME(Length)) == pdf_dict_get_int64(ctx, on_disk->obj, PDF_NAME(Length)))
				entry->stm_ofs = on_disk->stm_ofs;
			else
				in_use = 1;
		}
		f->segments[0].len = fz_maxi64(f->segments[0].len, doc->file_size);
		f->end = f->segments[0].len;
		while (!in_use && f->count > 1 && f->segments[f->count - 1].start >= KK_ATTACHED)
			CloseHandle(f->segments[--f->count].file);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- documents ---- */

/* A document without pages. */
static fz_buffer *kk_empty_document(fz_context *ctx)
{
	static const char objects[] = "%PDF-1.7\n%\xE2\xE3\xCF\xD3\n"
		"1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n"
		"2 0 obj\n<</Type/Pages/Count 0/Kids[]>>\nendobj\n";
	int first = (int)(strstr(objects, "1 0 obj") - objects);
	int second = (int)(strstr(objects, "2 0 obj") - objects);
	fz_buffer *buf = fz_new_buffer(ctx, 512);
	fz_try(ctx)
	{
		fz_append_string(ctx, buf, objects);
		fz_append_printf(ctx, buf, "xref\n0 3\n0000000000 65535 f \n%010d 00000 n \n%010d 00000 n \n", first, second);
		fz_append_printf(ctx, buf, "trailer\n<</Size 3/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n", (int)strlen(objects));
	}
	fz_catch(ctx)
	{
		fz_drop_buffer(ctx, buf);
		fz_rethrow(ctx);
	}
	return buf;
}

/*
 * Opens a file, or a new document if there is no path. With `tail` or `tail_path` the document consists of
 * the first `file_len` bytes of the file followed by that memory block or file: so a second, independent
 * copy of a document with unsaved changes is made.
 */
int kk_open(fz_context *ctx, const wchar_t *path, int64_t file_len, const uint8_t *tail, size_t tail_len, const wchar_t *tail_path, pdf_document **out)
{
	fz_stream *stm = NULL;
	fz_buffer *head = NULL, *buf = NULL;
	fz_var(stm);
	fz_var(head);
	fz_var(buf);
	fz_try(ctx)
	{
		if (!path)
			head = kk_empty_document(ctx);
		if (tail_len)
			buf = fz_new_buffer_from_copied_data(ctx, tail, tail_len);
		stm = kk_open_parts(ctx, path, file_len, head, buf, tail_path);
		*out = pdf_open_document_with_stream(ctx, stm);
	}
	fz_always(ctx)
	{
		fz_drop_stream(ctx, stm);
		fz_drop_buffer(ctx, head);
		fz_drop_buffer(ctx, buf);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* The data is not copied: it has to exist as long as the document. */
int kk_open_memory(fz_context *ctx, const uint8_t *data, size_t len, pdf_document **out)
{
	fz_stream *stm = NULL;
	fz_buffer *buf = NULL;
	fz_var(stm);
	fz_var(buf);
	fz_try(ctx)
	{
		buf = fz_new_buffer_from_shared_data(ctx, data, len);
		stm = kk_open_parts(ctx, NULL, 0, buf, NULL, NULL);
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

void kk_drop_document(fz_context *ctx, pdf_document *doc)
{
	pdf_drop_document(ctx, doc);
}

/* Looks for all objects in the whole file instead of trusting its table of objects. */
int kk_repair(fz_context *ctx, pdf_document *doc)
{
	fz_try(ctx)
		if (!doc->repair_attempted)
			pdf_repair_xref(ctx, doc);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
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
