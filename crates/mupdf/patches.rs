//! Corrections of MuPDF, applied to copies of its files while building.
//!
//! The downloaded sources stay untouched. If an update of MuPDF changes the surrounding code, the build
//! stops with a message that names the edit, so a correction can never get lost silently.

use std::fs;
use std::path::{Path, PathBuf};

pub struct Patch {
    /// Path below the MuPDF folder.
    pub file: &'static str,
    edits: &'static [Edit],
}

enum Edit {
    /// Replaces a text that must occur exactly this many times.
    Replace(usize, &'static str, &'static str),
    /// Replaces everything from the first text up to the second one, which stays.
    Between(&'static str, &'static str, &'static str),
}

use Edit::{Between, Replace};

pub const PATCHES: &[Patch] = &[
    // Cross-reference streams store offsets in four bytes, which breaks files larger than 4 GB.
    Patch {
        file: "source/pdf/pdf-write.c",
        edits: &[
            Replace(1, "\t\tint f1, f2, f3;\n", "\t\tint f1, f3;\n\t\tint64_t f2;\n"),
            Replace(
                1,
                "\t\tfz_append_int32_be(ctx, fzbuf, f2);\n",
                "\t\tfz_append_byte(ctx, fzbuf, (int)(f2 >> 32) & 0xff);\n\
                 \t\tfz_append_int32_be(ctx, fzbuf, (int)(f2 & 0xffffffff));\n",
            ),
            Replace(1, "\t\tpdf_array_push_int(ctx, w, 4);\n", "\t\tpdf_array_push_int(ctx, w, 5);\n"),
        ],
    },
    // A stream cannot be longer than the file. But this document may read from several files, and its size is
    // unknown while it is being saved: contents were cut off then.
    Patch {
        file: "source/pdf/pdf-stream.c",
        edits: &[
            Replace(
                1,
                "static int64_t\npdf_stream_length(",
                "extern int64_t kk_readable_length(pdf_document *doc);\n\nstatic int64_t\npdf_stream_length(",
            ),
            Replace(1, "len > doc->file_size)", "len > kk_readable_length(doc))"),
        ],
    },
    // Damaged files. One object that cannot be read made MuPDF give up the whole file, or everything behind this
    // object. Now only the object itself is lost. (If the list of pages is missing then, the engine makes a new
    // one.)
    // Meeting such an object later, MuPDF used to read the file again from the beginning: all changes that were
    // not saved would have been lost without a word. This must not happen to a document that is being changed.
    Patch {
        file: "source/pdf/pdf-repair.c",
        edits: &[
            Replace(
                1,
                "\tif (doc->repair_attempted)\n",
                "\tif (doc->repair_attempted || doc->journal || doc->save_in_progress)\n",
            ),
            Replace(
                1,
                "\t\t\t\t\tif (roots->len == 0 ||\n\t\t\t\t\t\terrcode == FZ_ERROR_TRYLATER ||\n",
                "\t\t\t\t\tif (errcode == FZ_ERROR_TRYLATER ||\n",
            ),
            Replace(
                1,
                "\t\t\t\t\tfz_warn(ctx, \"cannot parse object (%d %d R) - ignoring rest of file\", num, gen);\n\t\t\t\t\tbreak;\n",
                "\t\t\t\t\tfz_warn(ctx, \"cannot parse object (%d %d R) - skipping it\", num, gen);\n\t\t\t\t\tnum = gen = 0;\n\t\t\t\t\tcontinue;\n",
            ),
            Replace(
                1,
                "\t\t\t\tdict = pdf_load_object(ctx, doc, list[i].num);\n\n\t\t\t\tfz_try(ctx)\n\t\t\t\t{\n\t\t\t\t\tlength =",
                "\t\t\t\tfz_try(ctx)\n\t\t\t\t\tdict = pdf_load_object(ctx, doc, list[i].num);\n\t\t\t\tfz_catch(ctx)\n\t\t\t\t{\n\
                 \t\t\t\t\tfz_rethrow_if(ctx, FZ_ERROR_TRYLATER);\n\t\t\t\t\tfz_rethrow_if(ctx, FZ_ERROR_SYSTEM);\n\
                 \t\t\t\t\tfz_report_error(ctx);\n\t\t\t\t\tentry = pdf_get_populating_xref_entry(ctx, doc, list[i].num);\n\
                 \t\t\t\t\tentry->type = 'f';\n\t\t\t\t\tentry->ofs = entry->stm_ofs = 0;\n\t\t\t\t\tcontinue;\n\t\t\t\t}\n\n\
                 \t\t\t\tfz_try(ctx)\n\t\t\t\t{\n\t\t\t\t\tlength =",
            ),
            Replace(
                1,
                "\t\t\tdict = pdf_load_object(ctx, doc, i);\n\t\t\tfz_try(ctx)\n\t\t\t{\n\t\t\t\tif (pdf_name_eq(",
                "\t\t\tdict = NULL;\n\t\t\tfz_var(dict);\n\t\t\tfz_try(ctx)\n\t\t\t{\n\t\t\t\tdict = pdf_load_object(ctx, doc, i);\n\t\t\t\tif (pdf_name_eq(",
            ),
        ],
    },
    // Undo history. Before every change MuPDF walked through all objects already changed by the operation, so
    // inserting or rotating thousands of pages took minutes. One bit per object answers the question at once.
    Patch {
        file: "source/pdf/pdf-object.c",
        edits: &[
            Replace(
                1,
                "\tpdf_journal_fragment *tail;\n} pdf_journal_entry;\n",
                r#"	pdf_journal_fragment *tail;
	unsigned char *seen; /* one bit for every object that has a fragment */
	int seen_len;
} pdf_journal_entry;

static int kk_seen(const pdf_journal_entry *entry, int num)
{
	return num >= 0 && (num >> 3) < entry->seen_len && (entry->seen[num >> 3] >> (num & 7) & 1);
}

static void kk_see(fz_context *ctx, pdf_journal_entry *entry, int num)
{
	int byte = num >> 3;
	if (num < 0)
		return;
	if (byte >= entry->seen_len)
	{
		int len = fz_maxi(byte + 1, entry->seen_len * 2) + 64;
		entry->seen = fz_realloc(ctx, entry->seen, len);
		memset(entry->seen + entry->seen_len, 0, len - entry->seen_len);
		entry->seen_len = len;
	}
	entry->seen[byte] |= 1 << (num & 7);
}
"#,
            ),
            Replace(3, "fz_free(ctx, entry->title);\n", "fz_free(ctx, entry->title), fz_free(ctx, entry->seen);\n"),
            // Undo forgets loaded fonts and pictures whose objects it changes, but taking back an operation
            // did not: a font that had grown meanwhile still seemed to have its new letters.
            Replace(
                1,
                "\tswap_fragments(ctx, doc, entry);\n\n\t/* And discard entry. */\n",
                "\tswap_fragments(ctx, doc, entry);\n\tpdf_drop_page_tree_internal(ctx, doc);\n\t{\n\t\tpdf_journal_fragment *frag;\n\
                 \t\tfor (frag = entry->head; frag; frag = frag->next)\n\
                 \t\t\tpdf_purge_object_from_store(ctx, doc, frag->obj_num);\n\t}\n\n\t/* And discard entry. */\n",
            ),
            // Steps that were undone can be redone until another one is complete. MuPDF dropped them as soon as an
            // operation changed something, even if this operation was taken back then.
            Replace(
                1,
                "\t\tdiscard_journal_entries(ctx, doc->journal->current ? &doc->journal->current->next : &doc->journal->head);\n",
                "\t\t/* kokodoc: not before the operation is complete. */\n",
            ),
            Replace(
                1,
                "\tentry = doc->journal->pending;\n\tassert(entry);\n",
                "\tentry = doc->journal->pending;\n\tassert(entry);\n\tif (entry && entry->head)\n\
                 \t\tdiscard_journal_entries(ctx, doc->journal->current ? &doc->journal->current->next : &doc->journal->head);\n",
            ),
            Between(
                "static void resolve_undo(",
                "/* Call this to end an operation. */",
                r#"static void resolve_undo(fz_context *ctx, pdf_journal_entry *entry)
{
	pdf_journal_fragment *current, *next;

	if (entry->seen_len)
		memset(entry->seen, 0, entry->seen_len);
	for (current = entry->head; current; current = next)
	{
		next = current->next;
		if (!kk_seen(entry, current->obj_num))
		{
			kk_see(ctx, entry, current->obj_num);
			entry->tail = current;
			continue;
		}
		pdf_drop_obj(ctx, current->inactive);
		fz_drop_buffer(ctx, current->stream);
		current->prev->next = next;
		if (next)
			next->prev = current->prev;
		fz_free(ctx, current);
	}
}

"#,
            ),
            Replace(
                1,
                "\t\t\t\tentry->prev->head = entry->head;\n\t\t\t\tentry->prev->tail = entry->tail;\n",
                "\t\t\t\tentry->prev->head = entry->head;\n\t\t\t\tentry->prev->tail = entry->tail;\n\
                 \t\t\t\tresolve_undo(ctx, entry->prev);\n",
            ),
            Replace(
                1,
                "\t\t/* Explicit operation. Move the entry off the pending list. */\n",
                "\t\tfz_free(ctx, entry->seen);\n\t\tentry->seen = NULL;\n\t\tentry->seen_len = 0;\n",
            ),
            Replace(
                1,
                "\t\tfrag->stream = copy_stream;\n",
                "\t\tfrag->stream = copy_stream;\n\t\tkk_see(ctx, entry, parent);\n",
            ),
            Replace(
                1,
                "\t\tfor (frag = entry->head; frag != NULL; frag = frag->next)\n\t\t\tif (frag->obj_num == parent)\n\
                 \t\t\t{\n\t\t\t\tentry = NULL;\n\t\t\t\tbreak; /* Already stashed this one! */\n\t\t\t}\n",
                "\t\tif (kk_seen(entry, parent))\n\t\t\tentry = NULL;\n",
            ),
        ],
    },
    // MuPDF draws an arrow with the word "SIGN" on signature fields that are still empty, on paper, too, and even
    // if the file says how the field should look. Pages are shown as they are.
    Patch {
        file: "source/pdf/pdf-appearance.c",
        edits: &[Replace(
            1,
            "\t\t\t\tif (pdf_signature_is_signed(ctx, annot->page->doc, annot->obj))\n",
            "\t\t\t\t/* kokodoc: the same for empty ones. */\n",
        )],
    },
    //
    // One global lock was taken for every malloc, free and reference count, so twelve threads drew a
    // drawing three times slower than one. Windows' malloc is thread-safe, and the counters are atomic now.
    // The lock still protects the resource store.
    Patch {
        file: "include/mupdf/fitz/context.h",
        edits: &[Between(
            "static inline void *\nfz_keep_imp_aux(",
            "static inline void *\nfz_unconst(",
            r#"#include <intrin.h>

/* Counters of zero or less belong to objects that are never freed. */
#define KK_COUNTER(NAME, TYPE, VOLATILE, ADD) \
static inline void *fz_keep_imp##NAME##_aux(fz_context *ctx, void *p, TYPE *refs) \
{ \
	(void)ctx; \
	if (p && *(volatile TYPE *)refs > 0) \
		ADD((VOLATILE *)refs, 1); \
	return p; \
} \
static inline int fz_drop_imp##NAME##_aux(fz_context *ctx, void *p, TYPE *refs) \
{ \
	(void)ctx; \
	return p && *(volatile TYPE *)refs > 0 && ADD((VOLATILE *)refs, -1) == 1; \
}

KK_COUNTER(, int, volatile long, _InterlockedExchangeAdd)
KK_COUNTER(8, int8_t, volatile char, _InterlockedExchangeAdd8)
KK_COUNTER(16, int16_t, volatile short, _InterlockedExchangeAdd16)

#define fz_keep_imp_locked_aux fz_keep_imp_aux
#define fz_keep_imp8_locked_aux fz_keep_imp8_aux

"#,
        )],
    },
    Patch {
        file: "source/fitz/memory.c",
        edits: &[
            Replace(
                1,
                "\tvoid *p;\n\tint phase = 0;\n\n\tfz_lock(ctx, FZ_LOCK_ALLOC);\n",
                "\tvoid *p;\n\tint phase = 0;\n\n\tp = ctx->alloc.malloc(ctx->alloc.user, size);\n\tif (p != NULL)\n\t\treturn p;\n\
                 \tfz_lock(ctx, FZ_LOCK_ALLOC);\n",
            ),
            Replace(
                1,
                "\tvoid *q;\n\tint phase = 0;\n\n\tfz_lock(ctx, FZ_LOCK_ALLOC);\n",
                "\tvoid *q;\n\tint phase = 0;\n\n\tq = ctx->alloc.realloc(ctx->alloc.user, p, size);\n\tif (q != NULL)\n\t\treturn q;\n\
                 \tfz_lock(ctx, FZ_LOCK_ALLOC);\n",
            ),
            Replace(
                1,
                "\t\tfz_lock(ctx, FZ_LOCK_ALLOC);\n\t\tctx->alloc.free(ctx->alloc.user, p);\n\t\tfz_unlock(ctx, FZ_LOCK_ALLOC);\n",
                "\t\tctx->alloc.free(ctx->alloc.user, p);\n",
            ),
        ],
    },
    // The store changes counters directly while holding the lock; other threads no longer take it for that.
    Patch {
        file: "source/fitz/store.c",
        edits: &[
            Replace(
                1,
                "#include <assert.h>\n",
                "#include <assert.h>\n\n\
                 #define KK_INC(R) _InterlockedIncrement((volatile long *)&(R))\n\
                 #define KK_DEC(R) _InterlockedDecrement((volatile long *)&(R))\n",
            ),
            Replace(5, "--item->val->refs == 0", "KK_DEC(item->val->refs) == 0"),
            Replace(2, "--s->storable.refs == 0", "KK_DEC(s->storable.refs) == 0"),
            Replace(1, "\t\t++s->storable.refs;\n", "\t\tKK_INC(s->storable.refs);\n"),
            Replace(1, "\texisting->val->refs++;\n", "\tKK_INC(existing->val->refs);\n"),
            Replace(1, "\t\tval->refs++;\n", "\t\tKK_INC(val->refs);\n"),
            Replace(1, "\titem->val->refs++;\n", "\tKK_INC(item->val->refs);\n"),
            Replace(1, "\tnext->val->refs++;\n", "\tKK_INC(next->val->refs);\n"),
            Replace(1, "\tnext->val->refs--;\n", "\tKK_DEC(next->val->refs);\n"),
            Replace(1, "num = --s->refs;", "num = KK_DEC(s->refs);"),
        ],
    },
    Patch {
        file: "source/fitz/path.c",
        edits: &[
            Replace(
                1,
                "\tfz_lock(ctx, FZ_LOCK_ALLOC);\n\t/* Technically, we should only access ->refs with the lock held,\n",
                "\t/* Technically, we should only access ->refs with the lock held,\n",
            ),
            Replace(
                1,
                "\tfz_keep_imp8_locked(ctx, path, &path->refs);\n\tfz_unlock(ctx, FZ_LOCK_ALLOC);\n",
                "\tfz_keep_imp8(ctx, path, &path->refs);\n",
            ),
        ],
    },
    // Replaying a list changed a counter inside the shared list for every path, so processor cores kept
    // taking the memory away from each other. The caller holds the list: its contents cannot disappear.
    // The function is the last one in its file.
    Patch {
        file: "source/fitz/list-device.c",
        edits: &[Replace(
            1,
            "void\nfz_run_display_list(fz_context *ctx, fz_display_list *list,",
            r#"#define fz_keep_colorspace(CTX, X) ((fz_colorspace *)(X))
#define fz_drop_colorspace(CTX, X) ((void)0)
#define fz_keep_stroke_state(CTX, X) ((fz_stroke_state *)(X))
#define fz_drop_stroke_state(CTX, X) ((void)0)
#define fz_keep_path(CTX, X) ((fz_path *)(X))
#define fz_drop_path(CTX, X) ((void)0)

void
fz_run_display_list(fz_context *ctx, fz_display_list *list,"#,
        )],
    },
    //
    // JPEG 2000. MuPDF decodes one image at a time under the global FreeType lock, always in full size and
    // in one thread. Plain malloc needs no lock; the image is decoded at the size that is needed.
    Patch {
        file: "source/fitz/load-jpx.c",
        edits: &[
            Replace(1, "{\n\tfz_ft_lock(ctx);\n\n\tset_opj_context(ctx);\n}", "{\n\t(void)ctx;\n}"),
            Replace(1, "{\n\tset_opj_context(NULL);\n\n\tfz_ft_unlock(ctx);\n}", "{\n\t(void)ctx;\n}"),
            Replace(4, "\tfz_context *ctx = get_opj_context();\n\n\tassert(ctx != NULL);\n\n", ""),
            Replace(1, "Memento_label(fz_malloc_no_throw(ctx, size), \"fz_opj_malloc\")", "malloc(size)"),
            Replace(1, "fz_calloc_no_throw(ctx, n, size)", "calloc(n, size)"),
            Replace(1, "fz_realloc_no_throw(ctx, ptr, size)", "realloc(ptr, size)"),
            Replace(1, "\tfz_free(ctx, ptr);\n", "\tfree(ptr);\n"),
            Replace(
                1,
                "size_t size, fz_colorspace *defcs, int onlymeta)\n{\n\tfz_pixmap *img = NULL;",
                "size_t size, fz_colorspace *defcs, int onlymeta, int *reduce)\n{\n\tfz_pixmap *img = NULL;",
            ),
            Replace(
                1,
                "\tif (!onlymeta)\n\t{\n\t\tif (!opj_decode(codec, stream, jpx))",
                r#"	if (!onlymeta)
	{
		opj_codestream_info_v2_t *info = opj_get_cstr_info(codec);
		OPJ_UINT32 c;
		for (c = 0; info && info->m_default_tile_info.tccp_info && c < info->nbcomps; c++)
			*reduce = fz_mini(*reduce, (int)info->m_default_tile_info.tccp_info[c].numresolutions - 1);
		if (!info || !info->m_default_tile_info.tccp_info || *reduce < 0 || !opj_set_decoded_resolution_factor(codec, *reduce))
			*reduce = 0;
		if (info)
			opj_destroy_cstr_info(&info);
		if (((jpx->x1 - jpx->x0) >> *reduce) > 1000)
			opj_codec_set_threads(codec, 6);
		if (!opj_decode(codec, stream, jpx))"#,
            ),
            Replace(
                1,
                "\tw = state->width = jpx->x1 - jpx->x0;\n\th = state->height = jpx->y1 - jpx->y0;\n",
                r#"	w = state->width = onlymeta ? jpx->x1 - jpx->x0 : (jpx->x1 - jpx->x0 + (1 << *reduce) - 1) >> *reduce;
	h = state->height = onlymeta ? jpx->y1 - jpx->y0 : (jpx->y1 - jpx->y0 + (1 << *reduce) - 1) >> *reduce;
"#,
            ),
            Replace(
                1,
                "fz_pixmap *\nfz_load_jpx(fz_context *ctx, const unsigned char *data, size_t size, fz_colorspace *defcs)\n{\n\tfz_jpxd state = { 0 };",
                r#"fz_pixmap *kk_load_jpx_reduced(fz_context *ctx, const unsigned char *data, size_t size, fz_colorspace *defcs, int *reduce);

fz_pixmap *
fz_load_jpx(fz_context *ctx, const unsigned char *data, size_t size, fz_colorspace *defcs)
{
	int reduce = 0;
	return kk_load_jpx_reduced(ctx, data, size, defcs, &reduce);
}

/* `reduce`: how many times to halve the size; receives what was possible. */
fz_pixmap *
kk_load_jpx_reduced(fz_context *ctx, const unsigned char *data, size_t size, fz_colorspace *defcs, int *reduce)
{
	fz_jpxd state = { 0 };"#,
            ),
            Replace(1, "&state, data, size, defcs, 0);", "&state, data, size, defcs, 0, reduce);"),
            Replace(1, "&state, data, size, defcs, 1);", "&state, data, size, defcs, 1, NULL);"),
        ],
    },
    Patch {
        file: "source/fitz/image.c",
        edits: &[Replace(
            1,
            "\t\ttile = fz_load_jpx(ctx, image->buffer->buffer->data, image->buffer->buffer->len, image->super.colorspace);\n",
            r#"		{
			extern fz_pixmap *kk_load_jpx_reduced(fz_context *, const unsigned char *, size_t, fz_colorspace *, int *);
			int plain = !image->super.use_colorkey && !fz_colorspace_is_indexed(ctx, image->super.colorspace);
			int reduce = l2factor && plain ? *l2factor : 0;
			tile = kk_load_jpx_reduced(ctx, image->buffer->buffer->data, image->buffer->buffer->len, image->super.colorspace, &reduce);
			if (l2factor)
				*l2factor -= reduce;
		}
"#,
        )],
    },
];

impl Patch {
    /// Writes the corrected copy below `out` and returns its path.
    pub fn apply(&self, mupdf: &Path, out: &Path) -> PathBuf {
        let mut text = fs::read_to_string(mupdf.join(self.file)).unwrap().replace("\r\n", "\n");
        for edit in self.edits {
            text = match edit {
                Replace(count, old, new) => {
                    let found = text.matches(old).count();
                    assert_eq!(found, *count, "{}: this text was expected {count} times: {old:?}", self.file);
                    text.replace(old, new)
                }
                Between(from, to, new) => {
                    let start = text.find(from).unwrap_or_else(|| panic!("{}: not found: {from:?}", self.file));
                    let end =
                        start + text[start..].find(to).unwrap_or_else(|| panic!("{}: not found: {to:?}", self.file));
                    format!("{}{new}{}", &text[..start], &text[end..])
                }
            };
        }
        let target = out.join(self.file);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        // Keep the time stamp when nothing changed: it decides what has to be compiled again.
        if fs::read_to_string(&target).ok().as_deref() != Some(&text) {
            fs::write(&target, text).unwrap();
        }
        target
    }
}
