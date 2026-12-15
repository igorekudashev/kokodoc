/* Saving: complete files and appending changes. */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include "kk.h"

#include <stdlib.h>
#include <string.h>

/* Shared with the user interface thread. */
typedef struct
{
	volatile LONG64 written; /* bytes written so far */
	volatile LONG cancel; /* set to 1 to stop saving */
} kk_save_progress;

/* Output that continues a file or a memory block from a given position. */
typedef struct
{
	HANDLE file; /* INVALID_HANDLE_VALUE when writing to memory */
	fz_buffer *memory;
	int64_t pos;
	kk_save_progress *progress;
	int64_t shift; /* position 0 of the file corresponds to this offset of the document */
} kk_writer;

#define KK_WRITE_BUFFER (1 << 20)

static void kk_writer_write(fz_context *ctx, void *state, const void *data, size_t n)
{
	kk_writer *w = state;
	const unsigned char *p = data;
	if (w->memory)
	{
		fz_append_data(ctx, w->memory, data, n);
		w->pos += n;
		return;
	}
	while (n > 0)
	{
		DWORD part = n > 0x10000000 ? 0x10000000 : (DWORD)n;
		DWORD done = 0;
		OVERLAPPED at = { 0 };
		at.Offset = (DWORD)((w->pos - w->shift) & 0xffffffff);
		at.OffsetHigh = (DWORD)((w->pos - w->shift) >> 32);
		if (w->progress && w->progress->cancel)
			fz_throw(ctx, FZ_ERROR_ABORT, "saving was cancelled");
		if (!WriteFile(w->file, p, part, &done, &at) || done == 0)
			fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot write file (Windows error %lu)", GetLastError());
		w->pos += done;
		p += done;
		n -= done;
		if (w->progress)
			InterlockedExchangeAdd64(&w->progress->written, done);
	}
}

static int64_t kk_writer_tell(fz_context *ctx, void *state)
{
	(void)ctx;
	return ((kk_writer *)state)->pos;
}

static void kk_writer_open(fz_context *ctx, kk_writer *w, const wchar_t *path, DWORD disposition)
{
	w->file = CreateFileW(path, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
		NULL, disposition, FILE_ATTRIBUTE_NORMAL, NULL);
	if (w->file == INVALID_HANDLE_VALUE)
		fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot open file for writing (Windows error %lu)", GetLastError());
}

/* Writes the document through `w`; errors are thrown. */
static void kk_writer_run(fz_context *ctx, kk_writer *w, pdf_document *doc, const pdf_write_options *opts)
{
	fz_output *out = NULL;
	fz_var(out);
	fz_try(ctx)
	{
		out = fz_new_output(ctx, KK_WRITE_BUFFER, w, kk_writer_write, NULL, NULL);
		out->tell = kk_writer_tell;
		pdf_write_document(ctx, doc, out, opts);
		fz_close_output(ctx, out);
		if (!w->memory && !FlushFileBuffers(w->file))
			fz_throw(ctx, FZ_ERROR_SYSTEM, "cannot write file (Windows error %lu)", GetLastError());
	}
	fz_always(ctx)
		fz_drop_output(ctx, out);
	fz_catch(ctx)
		fz_rethrow(ctx);
}

/* Writes the decoded contents of a stream object to a new file. */
int kk_write_stream(fz_context *ctx, pdf_obj *obj, const wchar_t *path, kk_save_progress *progress)
{
	kk_writer w = { INVALID_HANDLE_VALUE, NULL, 0, progress, 0 };
	fz_stream *stm = NULL;
	unsigned char *block = NULL;

	fz_var(stm);
	fz_var(block);
	fz_try(ctx)
	{
		size_t n;
		stm = pdf_open_stream(ctx, obj);
		block = fz_malloc(ctx, KK_WRITE_BUFFER);
		kk_writer_open(ctx, &w, path, CREATE_ALWAYS);
		while ((n = fz_read(ctx, stm, block, KK_WRITE_BUFFER)) > 0)
			kk_writer_write(ctx, &w, block, n);
	}
	fz_always(ctx)
	{
		if (w.file != INVALID_HANDLE_VALUE)
			CloseHandle(w.file);
		fz_free(ctx, block);
		fz_drop_stream(ctx, stm);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- complete files ---- */

typedef struct
{
	int garbage; /* 0 none .. 3 de-duplicate */
	int compress;
	int use_object_streams;
	int encrypt; /* PDF_ENCRYPT_KEEP, PDF_ENCRYPT_NONE, PDF_ENCRYPT_AES_256 */
	int permissions;
	const char *owner_password;
	const char *user_password;
} kk_save_options;

int kk_encrypt_keep(void) { return PDF_ENCRYPT_KEEP; }
int kk_encrypt_none(void) { return PDF_ENCRYPT_NONE; }
int kk_encrypt_aes256(void) { return PDF_ENCRYPT_AES_256; }

/*
 * Writes a complete new file. Cleaning and renumbering change the document in memory, so this is
 * called on an independent copy that is thrown away afterwards.
 */
int kk_save_full(fz_context *ctx, pdf_document *doc, const wchar_t *path, const kk_save_options *o, kk_save_progress *progress)
{
	pdf_write_options opts = pdf_default_write_options;
	kk_writer w = { INVALID_HANDLE_VALUE, NULL, 0, progress, 0 };

	opts.do_garbage = o->garbage;
	opts.do_compress = o->compress;
	opts.do_compress_images = o->compress;
	opts.do_compress_fonts = o->compress;
	opts.do_use_objstms = o->use_object_streams;
	opts.do_encrypt = o->encrypt;
	opts.permissions = o->permissions;
	if (o->owner_password)
		fz_strlcpy(opts.opwd_utf8, o->owner_password, sizeof opts.opwd_utf8);
	if (o->user_password)
		fz_strlcpy(opts.upwd_utf8, o->user_password, sizeof opts.upwd_utf8);

	/* See the patch of pdf-repair.c: from here on an object that cannot be read is simply missing. */
	doc->repair_attempted = 1;

	fz_try(ctx)
	{
		kk_writer_open(ctx, &w, path, CREATE_ALWAYS);
		kk_writer_run(ctx, &w, doc, &opts);
	}
	fz_always(ctx)
		if (w.file != INVALID_HANDLE_VALUE)
			CloseHandle(w.file);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- appending changes ---- */

/*
 * MuPDF keeps all changes made since opening in one "incremental" cross-reference section, and undo
 * relies on that: undoing the first change of an object just blanks its entry, uncovering the original.
 * pdf_save_document() (as of 1.28.7) breaks this in several ways: after a save the section counts as part
 * of the file, so undo stops working; it never updates the known file size, so a second save cuts off the
 * first one; and it compares the complete old file byte by byte before every save.
 *
 * Therefore the section stays incremental for the whole session, and kk_disk_state remembers which
 * version of which object earlier saves have put on disk. Each save writes only the differences, including
 * the original version of an object whose change was saved and then undone.
 */
typedef struct
{
	int num;
	uint64_t hash; /* of the object's text form */
	fz_buffer *stm; /* kept, so the address cannot be reused by another stream */
} kk_saved_object;

typedef struct
{
	kk_saved_object *list; /* sorted by object number */
	int len;
	int table; /* size of the object table that the last save has written */
} kk_disk_state;

kk_disk_state *kk_new_disk_state(void)
{
	return calloc(1, sizeof(kk_disk_state));
}

static void free_saved_objects(fz_context *ctx, kk_saved_object *list, int len)
{
	int i;
	for (i = 0; i < len; i++)
		fz_drop_buffer(ctx, list[i].stm);
	free(list);
}

void kk_drop_disk_state(fz_context *ctx, kk_disk_state *disk)
{
	if (disk)
		free_saved_objects(ctx, disk->list, disk->len);
	free(disk);
}

static uint64_t hash_entry(fz_context *ctx, const pdf_xref_entry *entry)
{
	char small[4096];
	size_t len = 0, i;
	uint64_t hash = 14695981039346656037ULL; /* FNV-1a */
	char *text;
	if (entry->type == 'f' || !entry->obj)
		return 0;
	text = pdf_sprint_obj(ctx, small, sizeof small, &len, entry->obj, 1, 0);
	for (i = 0; i < len; i++)
		hash = (hash ^ (unsigned char)text[i]) * 1099511628211ULL;
	if (text != small)
		fz_free(ctx, text);
	return hash ? hash : 1;
}

/* Entry of the incremental section, or NULL when the object was not changed. */
static pdf_xref_entry *changed_entry(pdf_document *doc, int num)
{
	pdf_xref *top = &doc->xref_sections[0];
	if (doc->num_incremental_sections == 0 || num >= top->num_objects)
		return NULL;
	return top->subsec->table[num].type ? &top->subsec->table[num] : NULL;
}

static void blank_entry(fz_context *ctx, pdf_document *doc, int num)
{
	pdf_xref_entry *entry = changed_entry(doc, num);
	if (!entry)
		return;
	pdf_drop_obj(ctx, entry->obj);
	fz_drop_buffer(ctx, entry->stm_buf);
	memset(entry, 0, sizeof *entry);
}

typedef struct
{
	int num;
	char type; /* original type of a temporarily hidden entry */
	char write; /* goes to disk this time */
	char raised; /* original version, temporarily copied up from an older section */
	uint64_t hash;
} kk_change;

/* Compares every changed object with what is on disk. `changes` has room for all of them. */
static int collect_changes(fz_context *ctx, pdf_document *doc, const kk_disk_state *disk, int len, kk_change *changes)
{
	int num, saved = 0, count = 0;
	for (num = 0; num < len; num++)
	{
		pdf_xref_entry *entry = changed_entry(doc, num);
		const kk_saved_object *on_disk = NULL;
		kk_change *c = &changes[count];

		if (saved < disk->len && disk->list[saved].num == num)
			on_disk = &disk->list[saved++];
		if (!entry && !on_disk)
			continue;
		memset(c, 0, sizeof *c);
		c->num = num;
		if (entry)
		{
			c->hash = hash_entry(ctx, entry);
			c->write = !on_disk || on_disk->hash != c->hash || on_disk->stm != entry->stm_buf;
			count++;
		}
		else if (pdf_object_exists(ctx, doc, num))
		{
			/* The change was saved and then undone: the original has to be written again. */
			c->raised = c->write = 1;
			count++;
		}
		/* else: a new object that was saved and then undone; nothing refers to it any more. */
	}
	return count;
}

static int count_candidates(pdf_document *doc, const kk_disk_state *disk, int len)
{
	int num, n = disk->len;
	for (num = 0; num < len; num++)
		n += changed_entry(doc, num) != NULL;
	return n;
}

/* The complete object table while a shorter copy takes its place. */
typedef struct
{
	pdf_xref_entry *table;
	int len;
	int used; /* length of the copy */
} kk_full_table;

/*
 * Objects that were made and taken back again leave empty places at the end of the object table. They must not
 * count: the size that goes into the file is one more than the number of the last object. But they have to
 * come back after writing: numbers are never used a second time, because the history and the editor know
 * objects by their numbers.
 */
static void trim_table(fz_context *ctx, pdf_document *doc, const kk_disk_state *disk, kk_full_table *full)
{
	pdf_xref *top = &doc->xref_sections[0];
	int i, used, len = disk->table;
	pdf_xref_entry *copy;
	if (doc->num_incremental_sections != 1 || !top->subsec || top->subsec->next || top->subsec->start)
		return;
	for (i = 1; i < doc->num_xref_sections; i++)
		len = fz_maxi(len, doc->xref_sections[i].num_objects);
	for (used = top->num_objects; used > len && top->subsec->table[used - 1].type == 0; used--)
		;
	if (used == top->num_objects)
		return;
	copy = fz_malloc_array(ctx, fz_maxi(used, 1), pdf_xref_entry);
	memcpy(copy, top->subsec->table, used * sizeof *copy);
	full->table = top->subsec->table;
	full->len = top->num_objects;
	full->used = used;
	top->subsec->table = copy;
	top->subsec->len = top->num_objects = used;
}

/* Everything behind `used` has to be empty in the copy. */
static void restore_table(fz_context *ctx, pdf_document *doc, kk_full_table *full)
{
	pdf_xref *top = &doc->xref_sections[0];
	if (!full->table)
		return;
	memcpy(full->table, top->subsec->table, full->used * sizeof *full->table);
	fz_free(ctx, top->subsec->table);
	top->subsec->table = full->table;
	top->subsec->len = top->num_objects = full->len;
	full->table = NULL;
}

/*
 * Writes everything that differs from the file on disk to the end of that file (`path`), to memory
 * (`memory`) or to a new file of its own (`path` with `separate`). In the last two cases the document's own
 * state stays untouched. `written` receives the number of bytes: 0 when there was nothing to save.
 */
int kk_save_changes(fz_context *ctx, pdf_document *doc, kk_disk_state *disk, const wchar_t *path, int separate, kk_bytes *memory, kk_save_progress *progress, int64_t *written)
{
	pdf_write_options opts = pdf_default_write_options;
	kk_writer w = { INVALID_HANDLE_VALUE, NULL, 0, progress, 0 };
	pdf_journal *journal = doc->journal;
	int64_t old_size = doc->file_size;
	int64_t old_startxref = doc->startxref;
	int sections = doc->num_incremental_sections;
	int old_len = 0;
	kk_full_table full = { NULL, 0, 0 };
	kk_change *changes = NULL;
	kk_saved_object *list = NULL;
	int count = 0, writing = 0, i, n;

	*written = 0;
	fz_var(changes);
	fz_var(count);
	fz_var(writing);
	fz_var(old_len);
	fz_var(full);
	fz_var(list);

	fz_try(ctx)
	{
		if (!doc->file || doc->bias != 0 || sections > 1 || !pdf_can_be_saved_incrementally(ctx, doc))
			fz_throw(ctx, FZ_ERROR_ARGUMENT, "changes cannot be appended to this file");

		/* Nothing below may be recorded in the undo history. */
		doc->journal = NULL;

		trim_table(ctx, doc, disk, &full);
		old_len = pdf_xref_len(ctx, doc);
		n = count_candidates(doc, disk, old_len);
		changes = kk_malloc(ctx, n * sizeof *changes);
		list = kk_malloc(ctx, n * sizeof *list);
		n = collect_changes(ctx, doc, disk, old_len, changes);

		/* From here on fz_always has to undo what is done to the entries. */
		for (; count < n; count++)
		{
			kk_change *c = &changes[count];
			writing += c->write;
			if (c->raised)
			{
				pdf_cache_object(ctx, doc, c->num);
				pdf_xref_ensure_incremental_object(ctx, doc, c->num);
			}
			else if (!c->write)
			{
				pdf_xref_entry *entry = changed_entry(doc, c->num);
				c->type = entry->type;
				entry->type = 0;
			}
		}

		if (writing)
		{
			if (memory)
				w.memory = fz_new_buffer(ctx, KK_WRITE_BUFFER);
			else if (separate)
			{
				kk_writer_open(ctx, &w, path, CREATE_ALWAYS);
				w.shift = old_size;
			}
			else
			{
				LARGE_INTEGER size;
				kk_writer_open(ctx, &w, path, OPEN_EXISTING);
				if (!GetFileSizeEx(w.file, &size) || size.QuadPart != old_size)
					fz_throw(ctx, FZ_ERROR_ARGUMENT, "the file was changed by another program");
			}
			w.pos = old_size;
			doc->file_size = 0; /* nothing to verify or copy */
			opts.do_incremental = 1;
			opts.do_compress = opts.do_compress_images = opts.do_compress_fonts = 1;
			opts.dont_regenerate_id = 1;
			kk_writer_run(ctx, &w, doc, &opts);
			if (!memory && !separate)
				disk->table = doc->xref_sections[0].num_objects;
			*written = w.pos - old_size;
			if (memory)
				kk_bytes_from_buffer(ctx, memory, w.memory);
		}
	}
	fz_always(ctx)
	{
		/* Put the in-memory document back exactly as it was. */
		doc->num_incremental_sections = fz_maxi(doc->num_incremental_sections, sections);
		for (i = 0; i < count; i++)
		{
			if (changes[i].raised)
				blank_entry(ctx, doc, changes[i].num);
			else if (changes[i].type)
				doc->xref_sections[0].subsec->table[changes[i].num].type = changes[i].type;
			/* MuPDF remembers in which section it has found an object. While the entry was hidden, that was
			 * an older one, and from then on it would see the old version of the object. */
			doc->xref_index[changes[i].num] = 0;
		}
		pdf_drop_page_tree_internal(ctx, doc);
		if (old_len > 0)
			for (i = old_len; i < doc->xref_sections[0].num_objects; i++)
				blank_entry(ctx, doc, i); /* the cross-reference stream itself */
		restore_table(ctx, doc, &full);
		doc->journal = journal;
		doc->disallow_new_increments = 0;
		doc->xref_base = 0;
		fz_drop_buffer(ctx, w.memory);
	}
	fz_catch(ctx)
	{
		doc->file_size = old_size;
		doc->startxref = old_startxref;
		if (w.file != INVALID_HANDLE_VALUE)
		{
			LARGE_INTEGER at;
			at.QuadPart = old_size;
			if (!separate && w.pos > old_size && SetFilePointerEx(w.file, at, NULL, FILE_BEGIN))
				SetEndOfFile(w.file);
			CloseHandle(w.file);
		}
		free(changes);
		free(list);
		return kk_fail(ctx);
	}

	if (w.file != INVALID_HANDLE_VALUE)
		CloseHandle(w.file);
	if (memory || separate || !writing)
	{
		doc->file_size = old_size;
		doc->startxref = old_startxref;
		free(list);
	}
	else
	{
		/* Remember what is on disk now. Raised originals are equal to the base file: forget them. */
		for (i = n = 0; i < count; i++)
		{
			if (changes[i].raised)
				continue;
			list[n].num = changes[i].num;
			list[n].hash = changes[i].hash;
			list[n].stm = fz_keep_buffer(ctx, doc->xref_sections[0].subsec->table[changes[i].num].stm_buf);
			n++;
		}
		free_saved_objects(ctx, disk->list, disk->len);
		disk->list = list;
		disk->len = n;
		doc->file_size = w.pos;
	}
	free(changes);
	return KK_OK;
}

/* Whether the document differs from the file on disk. */
int kk_has_changes(fz_context *ctx, pdf_document *doc, const kk_disk_state *disk, int *out)
{
	kk_change *changes = NULL;
	fz_var(changes);
	*out = 0;
	fz_try(ctx)
	{
		int len = pdf_xref_len(ctx, doc);
		int i, n;
		changes = kk_malloc(ctx, count_candidates(doc, disk, len) * sizeof *changes);
		n = collect_changes(ctx, doc, disk, len, changes);
		for (i = 0; i < n; i++)
			*out |= changes[i].write;
	}
	fz_always(ctx)
		free(changes);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}
