/*
 * Copying pages from one document into another, with everything that belongs to them: links, form fields,
 * layers and bookmarks.
 *
 * Unlike pdf_graft_object() this works through a queue instead of calling itself, so long chains of objects
 * cannot exhaust the stack, and the contents of streams can stay in the source file (see kk_attach_file):
 * joining files of many gigabytes takes neither time nor memory until the result is saved.
 */

#include "kk.h"
#include "kk_pages.h"

#include <stdlib.h>
#include <string.h>

typedef struct
{
	pdf_document *dst, *src;
	int64_t base; /* where the source file can be read through `dst`; 0: contents are copied into memory */
	int64_t own_length; /* of the source file */
	int len; /* number of objects in the source */
	int *map; /* object number in the source -> in the destination */
	uint8_t *wanted; /* per source object: it is a page that is being copied */
	uint8_t *listed; /* per source object: a field or bookmark that is done */
	int *queue; /* source objects that have a new number but no value yet */
	int queued, done, capacity;
} copier;

/* ---- objects ---- */

static int copy_number(fz_context *ctx, copier *c, int num)
{
	if (c->map[num] == 0)
	{
		if (c->queued == c->capacity)
		{
			int capacity = c->capacity ? c->capacity * 2 : 256;
			c->queue = fz_realloc_array(ctx, c->queue, capacity, int);
			c->capacity = capacity;
		}
		c->map[num] = pdf_create_object(ctx, c->dst);
		c->queue[c->queued++] = num;
	}
	return c->map[num];
}

static pdf_obj *new_reference(fz_context *ctx, copier *c, int num)
{
	return pdf_new_indirect(ctx, c->dst, num, 0);
}

/* Destination array behind a named destination of the source. */
static pdf_obj *explicit_dest(fz_context *ctx, copier *c, pdf_obj *name)
{
	pdf_obj *dest = pdf_lookup_dest(ctx, c->src, name);
	if (pdf_is_dict(ctx, dest))
		dest = pdf_dict_get(ctx, dest, PDF_NAME(D));
	return pdf_is_array(ctx, dest) ? dest : NULL;
}

/* Copy of a value in which references point into the destination. */
static pdf_obj *copy_value(fz_context *ctx, copier *c, pdf_obj *obj, int depth)
{
	pdf_obj *copy = NULL;

	if (depth > 200)
		fz_throw(ctx, FZ_ERROR_LIMIT, "objects are nested too deeply");
	if (pdf_is_indirect(ctx, obj))
	{
		int num = pdf_to_num(ctx, obj);
		if (num <= 0 || num >= c->len)
			return PDF_NULL;
		return new_reference(ctx, c, copy_number(ctx, c, num));
	}

	fz_var(copy);
	fz_try(ctx)
	{
		int i, n;
		if (pdf_is_dict(ctx, obj))
		{
			int is_signature = pdf_name_eq(ctx, pdf_dict_get(ctx, obj, PDF_NAME(FT)), PDF_NAME(Sig));
			int is_jump = pdf_name_eq(ctx, pdf_dict_get(ctx, obj, PDF_NAME(S)), PDF_NAME(GoTo));
			n = pdf_dict_len(ctx, obj);
			copy = pdf_new_dict(ctx, c->dst, n);
			for (i = 0; i < n; i++)
			{
				pdf_obj *key = pdf_dict_get_key(ctx, obj, i);
				pdf_obj *val = pdf_dict_get_val(ctx, obj, i);
				/* Indices into the structure tree of the source, which is not copied. */
				if (key == PDF_NAME(StructParent) || key == PDF_NAME(StructParents))
					continue;
				/* A signature confirms the file it was made in and nothing else. */
				if (is_signature && key == PDF_NAME(V))
					continue;
				/* Names of places are unique only within one document. */
				if ((key == PDF_NAME(Dest) || (is_jump && key == PDF_NAME(D))) && (pdf_is_name(ctx, val) || pdf_is_string(ctx, val)))
				{
					val = explicit_dest(ctx, c, val);
					if (!val)
						continue;
				}
				pdf_dict_put_drop(ctx, copy, key, copy_value(ctx, c, val, depth + 1));
			}
		}
		else if (pdf_is_array(ctx, obj))
		{
			n = pdf_array_len(ctx, obj);
			copy = pdf_new_array(ctx, c->dst, n);
			for (i = 0; i < n; i++)
				pdf_array_push_drop(ctx, copy, copy_value(ctx, c, pdf_array_get(ctx, obj, i), depth + 1));
		}
		else
			copy = pdf_keep_obj(ctx, obj);
	}
	fz_catch(ctx)
	{
		pdf_drop_obj(ctx, copy);
		fz_rethrow(ctx);
	}
	return copy;
}

/* Parts of the source that must not follow a copied object: other pages and the document itself. */
static int stays_behind(fz_context *ctx, pdf_obj *obj)
{
	pdf_obj *type = pdf_dict_get(ctx, obj, PDF_NAME(Type));
	if (type)
		return type == PDF_NAME(Page) || type == PDF_NAME(Pages) || type == PDF_NAME(Catalog) ||
			type == PDF_NAME(StructTreeRoot) || type == PDF_NAME(StructElem);
	if (pdf_dict_get(ctx, obj, PDF_NAME(Kids)) && pdf_dict_get(ctx, obj, PDF_NAME(Count)))
		return 1;
	return pdf_dict_get(ctx, obj, PDF_NAME(MediaBox)) != NULL;
}

static void copy_object(fz_context *ctx, copier *c, int num)
{
	pdf_obj *obj = NULL, *copy = NULL;
	fz_buffer *contents = NULL;
	int target = c->map[num];

	fz_var(obj);
	fz_var(copy);
	fz_var(contents);
	fz_try(ctx)
	{
		if (pdf_object_exists(ctx, c->src, num))
			obj = pdf_load_object(ctx, c->src, num);
		if (!obj || stays_behind(ctx, obj))
			pdf_update_object(ctx, c->dst, target, PDF_NULL);
		else
		{
			copy = copy_value(ctx, c, obj, 0);
			if (pdf_obj_num_is_stream(ctx, c->src, num))
			{
				pdf_xref_entry *from = pdf_get_xref_entry_no_null(ctx, c->src, num);
				if (c->base && !from->stm_buf && from->stm_ofs < c->own_length)
				{
					pdf_update_object(ctx, c->dst, target, copy);
					pdf_get_xref_entry_no_null(ctx, c->dst, target)->stm_ofs = c->base + from->stm_ofs;
				}
				else
				{
					pdf_xref_entry *to;
					contents = pdf_load_raw_stream_number(ctx, c->src, num);
					pdf_dict_put_int(ctx, copy, PDF_NAME(Length), fz_buffer_storage(ctx, contents, NULL));
					pdf_update_object(ctx, c->dst, target, copy);
					to = pdf_get_xref_entry_no_null(ctx, c->dst, target);
					fz_drop_buffer(ctx, to->stm_buf);
					to->stm_buf = fz_keep_buffer(ctx, contents);
				}
			}
			else
				pdf_update_object(ctx, c->dst, target, copy);
		}
	}
	fz_always(ctx)
	{
		pdf_drop_obj(ctx, obj);
		pdf_drop_obj(ctx, copy);
		fz_drop_buffer(ctx, contents);
	}
	fz_catch(ctx)
		fz_rethrow(ctx);
}

/* Gives values to all objects that are referred to by now. */
static void finish_queue(fz_context *ctx, copier *c)
{
	for (; c->done < c->queued; c->done++)
		copy_object(ctx, c, c->queue[c->done]);
}

/* ---- pages ---- */

static void copy_page(fz_context *ctx, copier *c, pdf_obj *page, int target, pdf_obj *parent)
{
	static pdf_obj *const inherited[] = { PDF_NAME(MediaBox), PDF_NAME(CropBox), PDF_NAME(Rotate), PDF_NAME(Resources) };
	pdf_obj *copy = NULL;
	fz_var(copy);
	fz_try(ctx)
	{
		int i, n = pdf_dict_len(ctx, page);
		copy = pdf_new_dict(ctx, c->dst, n + 4);
		for (i = 0; i < n; i++)
		{
			pdf_obj *key = pdf_dict_get_key(ctx, page, i);
			/* B: threads of articles that run through the source. */
			if (key == PDF_NAME(Parent) || key == PDF_NAME(StructParents) || key == PDF_NAME(B))
				continue;
			pdf_dict_put_drop(ctx, copy, key, copy_value(ctx, c, pdf_dict_get_val(ctx, page, i), 0));
		}
		for (i = 0; i < (int)nelem(inherited); i++)
			if (!pdf_dict_get(ctx, page, inherited[i]))
			{
				pdf_obj *value = pdf_dict_get_inheritable(ctx, page, inherited[i]);
				if (value)
					pdf_dict_put_drop(ctx, copy, inherited[i], copy_value(ctx, c, value, 0));
			}
		kk_shield_page(ctx, copy, parent);
		pdf_dict_put(ctx, copy, PDF_NAME(Type), PDF_NAME(Page));
		pdf_dict_put(ctx, copy, PDF_NAME(Parent), parent);
		pdf_update_object(ctx, c->dst, target, copy);
	}
	fz_always(ctx)
		pdf_drop_obj(ctx, copy);
	fz_catch(ctx)
		fz_rethrow(ctx);
}

static void copy_pages(fz_context *ctx, copier *c, const int *pages, int n, int at)
{
	pdf_obj **refs = fz_calloc(ctx, n, sizeof *refs);
	fz_try(ctx)
	{
		pdf_obj *parent;
		int i, position;
		/* All numbers first: links and fields refer to pages further on. */
		for (i = 0; i < n; i++)
		{
			int num = pdf_to_num(ctx, pdf_lookup_page_obj(ctx, c->src, pages[i]));
			int target = pdf_create_object(ctx, c->dst);
			refs[i] = new_reference(ctx, c, target);
			if (num > 0 && num < c->len && c->map[num] == 0)
			{
				c->map[num] = target;
				c->wanted[num] = 1;
			}
		}
		kk_find_place(ctx, c->dst, at, &parent, &position);
		for (i = 0; i < n; i++)
		{
			copy_page(ctx, c, pdf_lookup_page_obj(ctx, c->src, pages[i]), pdf_to_num(ctx, refs[i]), parent);
			finish_queue(ctx, c);
		}
		kk_add_kids(ctx, c->dst, parent, position, refs, n);
		kk_move_labels(ctx, c->dst, NULL, 0, at, n);
	}
	fz_always(ctx)
	{
		int i;
		for (i = 0; i < n; i++)
			pdf_drop_obj(ctx, refs[i]);
		fz_free(ctx, refs);
	}
	fz_catch(ctx)
		fz_rethrow(ctx);
}

/* ---- layers ---- */

static int contains(fz_context *ctx, pdf_obj *list, int num)
{
	int i, n = pdf_array_len(ctx, list);
	for (i = 0; i < n; i++)
		if (pdf_to_num(ctx, pdf_array_get(ctx, list, i)) == num)
			return 1;
	return 0;
}

static pdf_obj *get_or_add_dict(fz_context *ctx, pdf_obj *dict, pdf_obj *key)
{
	pdf_obj *value = pdf_dict_get(ctx, dict, key);
	return pdf_is_dict(ctx, value) ? value : pdf_dict_put_dict(ctx, dict, key, 4);
}

static pdf_obj *get_or_add_array(fz_context *ctx, pdf_obj *dict, pdf_obj *key)
{
	pdf_obj *value = pdf_dict_get(ctx, dict, key);
	return pdf_is_array(ctx, value) ? value : pdf_dict_put_array(ctx, dict, key, 4);
}

/* Layers that are hidden in the source have to stay hidden. */
static void copy_layers(fz_context *ctx, copier *c)
{
	pdf_obj *from = pdf_dict_getp(ctx, pdf_trailer(ctx, c->src), "Root/OCProperties");
	pdf_obj *groups = pdf_dict_get(ctx, from, PDF_NAME(OCGs));
	pdf_obj *state = pdf_dict_get(ctx, from, PDF_NAME(D));
	int all_off = pdf_name_eq(ctx, pdf_dict_get(ctx, state, PDF_NAME(BaseState)), PDF_NAME(OFF));
	int i, n = pdf_array_len(ctx, groups);

	for (i = 0; i < n; i++)
	{
		int num = pdf_to_num(ctx, pdf_array_get(ctx, groups, i));
		int hidden, target;
		pdf_obj *to, *to_state;
		if (num <= 0 || num >= c->len || c->map[num] == 0)
			continue; /* not used on the copied pages */
		target = c->map[num];
		hidden = contains(ctx, pdf_dict_get(ctx, state, PDF_NAME(OFF)), num) ||
			(all_off && !contains(ctx, pdf_dict_get(ctx, state, PDF_NAME(ON)), num));
		to = get_or_add_dict(ctx, pdf_dict_get(ctx, pdf_trailer(ctx, c->dst), PDF_NAME(Root)), PDF_NAME(OCProperties));
		to_state = get_or_add_dict(ctx, to, PDF_NAME(D));
		pdf_array_push_drop(ctx, get_or_add_array(ctx, to, PDF_NAME(OCGs)), new_reference(ctx, c, target));
		pdf_array_push_drop(ctx, get_or_add_array(ctx, to_state, PDF_NAME(Order)), new_reference(ctx, c, target));
		pdf_array_push_drop(ctx, get_or_add_array(ctx, to_state, hidden ? PDF_NAME(OFF) : PDF_NAME(ON)), new_reference(ctx, c, target));
	}
}

/* ---- form fields ---- */

static int field_name_exists(fz_context *ctx, pdf_obj *fields, const char *name)
{
	int i, n = pdf_array_len(ctx, fields);
	for (i = 0; i < n; i++)
		if (!strcmp(pdf_dict_get_text_string(ctx, pdf_array_get(ctx, fields, i), PDF_NAME(T)), name))
			return 1;
	return 0;
}

/* Fonts and other resources that appearances of fields are built from. */
static void copy_form_resources(fz_context *ctx, copier *c, pdf_obj *from_form, pdf_obj *to_form)
{
	pdf_obj *from = pdf_dict_get(ctx, from_form, PDF_NAME(DR));
	pdf_obj *to;
	int i, k, n = pdf_dict_len(ctx, from);
	if (n == 0)
		return;
	to = get_or_add_dict(ctx, to_form, PDF_NAME(DR));
	for (i = 0; i < n; i++)
	{
		pdf_obj *kind = pdf_dict_get_key(ctx, from, i);
		pdf_obj *items = pdf_dict_get_val(ctx, from, i);
		pdf_obj *to_items;
		if (!pdf_is_dict(ctx, items))
			continue;
		to_items = get_or_add_dict(ctx, to, kind);
		for (k = 0; k < pdf_dict_len(ctx, items); k++)
		{
			pdf_obj *name = pdf_dict_get_key(ctx, items, k);
			if (!pdf_dict_get(ctx, to_items, name))
				pdf_dict_put_drop(ctx, to_items, name, copy_value(ctx, c, pdf_dict_get_val(ctx, items, k), 0));
		}
	}
}

static void copy_fields(fz_context *ctx, copier *c, const int *pages, int n)
{
	pdf_obj *from_form = pdf_dict_getp(ctx, pdf_trailer(ctx, c->src), "Root/AcroForm");
	pdf_obj *form = NULL, *fields = NULL;
	int i, k, depth;

	for (i = 0; from_form && i < n; i++)
	{
		pdf_obj *annots = pdf_dict_get(ctx, pdf_lookup_page_obj(ctx, c->src, pages[i]), PDF_NAME(Annots));
		for (k = 0; k < pdf_array_len(ctx, annots); k++)
		{
			pdf_obj *field = pdf_array_get(ctx, annots, k);
			pdf_obj *copy;
			const char *name;
			char unique[1024];
			int num, suffix;

			if (!pdf_name_eq(ctx, pdf_dict_get(ctx, field, PDF_NAME(Subtype)), PDF_NAME(Widget)))
				continue;
			for (depth = 0; depth < KK_MAX_DEPTH && pdf_dict_get(ctx, field, PDF_NAME(Parent)); depth++)
				field = pdf_dict_get(ctx, field, PDF_NAME(Parent));
			num = pdf_to_num(ctx, field);
			if (num <= 0 || num >= c->len || c->listed[num] || c->map[num] == 0)
				continue;
			c->listed[num] = 1;

			if (!fields)
			{
				pdf_obj *root = pdf_dict_get(ctx, pdf_trailer(ctx, c->dst), PDF_NAME(Root));
				int is_new = !pdf_is_dict(ctx, pdf_dict_get(ctx, root, PDF_NAME(AcroForm)));
				form = get_or_add_dict(ctx, root, PDF_NAME(AcroForm));
				fields = get_or_add_array(ctx, form, PDF_NAME(Fields));
				copy_form_resources(ctx, c, from_form, form);
				if (is_new && pdf_dict_get(ctx, from_form, PDF_NAME(NeedAppearances)))
					pdf_dict_put(ctx, form, PDF_NAME(NeedAppearances), pdf_dict_get(ctx, from_form, PDF_NAME(NeedAppearances)));
			}

			/* Two forms can use the same names: the fields must not become one. */
			name = pdf_dict_get_text_string(ctx, field, PDF_NAME(T));
			fz_strlcpy(unique, name, sizeof unique);
			for (suffix = 2; *name && field_name_exists(ctx, fields, unique); suffix++)
				fz_snprintf(unique, sizeof unique, "%s_%d", name, suffix);

			copy = new_reference(ctx, c, c->map[num]);
			fz_try(ctx)
			{
				if (strcmp(unique, name))
					pdf_dict_put_text_string(ctx, copy, PDF_NAME(T), unique);
				if (!pdf_dict_get(ctx, field, PDF_NAME(DA)) && pdf_dict_get(ctx, from_form, PDF_NAME(DA)))
					pdf_dict_put(ctx, copy, PDF_NAME(DA), pdf_dict_get(ctx, from_form, PDF_NAME(DA)));
				pdf_array_push(ctx, fields, copy);
			}
			fz_always(ctx)
				pdf_drop_obj(ctx, copy);
			fz_catch(ctx)
				fz_rethrow(ctx);
		}
	}
	finish_queue(ctx, c);
}

/* ---- bookmarks ---- */

/*
 * Copies the bookmarks below `from` that lead to copied pages, together with the headings above them, and
 * links them to the new item `to` (not stored yet), which will have the number `to_num`. Returns how many
 * items are visible when `to` is open.
 */
static int copy_bookmarks(fz_context *ctx, copier *c, pdf_obj *from, pdf_obj *to, int to_num, int depth)
{
	pdf_obj *item = pdf_dict_get(ctx, from, PDF_NAME(First));
	pdf_obj *previous = NULL, *copy = NULL; /* the previous one is stored when the next one is known */
	int previous_num = 0, visible = 0;

	fz_var(previous);
	fz_var(copy);
	fz_var(visible);
	fz_try(ctx)
	{
		for (; pdf_is_dict(ctx, item); item = pdf_dict_get(ctx, item, PDF_NAME(Next)))
		{
			pdf_obj *dest = kk_item_dest(ctx, c->src, item);
			pdf_obj *action = pdf_dict_get(ctx, item, PDF_NAME(A));
			int target = pdf_to_num(ctx, pdf_array_get(ctx, dest, 0));
			int leads = target > 0 && target < c->len && c->wanted[target];
			int elsewhere = action && !pdf_name_eq(ctx, pdf_dict_get(ctx, action, PDF_NAME(S)), PDF_NAME(GoTo));
			int num = pdf_to_num(ctx, item);
			int is_open = pdf_dict_get_int(ctx, item, PDF_NAME(Count)) > 0;
			int below, copy_num;

			if (num <= 0 || num >= c->len || c->listed[num] || depth > KK_MAX_DEPTH)
				break;
			c->listed[num] = 1;

			copy_num = pdf_create_object(ctx, c->dst);
			copy = pdf_new_dict(ctx, c->dst, 8);
			below = copy_bookmarks(ctx, c, item, copy, copy_num, depth + 1);
			if (!leads && !elsewhere && below == 0)
			{
				pdf_drop_obj(ctx, copy);
				copy = NULL;
				continue;
			}
			if (below)
				pdf_dict_put_int(ctx, copy, PDF_NAME(Count), is_open ? below : -below);
			pdf_dict_put_drop(ctx, copy, PDF_NAME(Title), copy_value(ctx, c, pdf_dict_get(ctx, item, PDF_NAME(Title)), 0));
			if (leads)
				pdf_dict_put_drop(ctx, copy, PDF_NAME(Dest), copy_value(ctx, c, dest, 0));
			else if (elsewhere)
				pdf_dict_put_drop(ctx, copy, PDF_NAME(A), copy_value(ctx, c, action, 0));
			if (pdf_dict_get(ctx, item, PDF_NAME(C)))
				pdf_dict_put_drop(ctx, copy, PDF_NAME(C), copy_value(ctx, c, pdf_dict_get(ctx, item, PDF_NAME(C)), 0));
			if (pdf_dict_get(ctx, item, PDF_NAME(F)))
				pdf_dict_put_drop(ctx, copy, PDF_NAME(F), copy_value(ctx, c, pdf_dict_get(ctx, item, PDF_NAME(F)), 0));
			pdf_dict_put_drop(ctx, copy, PDF_NAME(Parent), new_reference(ctx, c, to_num));
			if (previous)
			{
				pdf_dict_put_drop(ctx, copy, PDF_NAME(Prev), new_reference(ctx, c, previous_num));
				pdf_dict_put_drop(ctx, previous, PDF_NAME(Next), new_reference(ctx, c, copy_num));
				pdf_update_object(ctx, c->dst, previous_num, previous);
				pdf_drop_obj(ctx, previous);
			}
			else
				pdf_dict_put_drop(ctx, to, PDF_NAME(First), new_reference(ctx, c, copy_num));
			previous = copy;
			previous_num = copy_num;
			copy = NULL;
			visible += 1 + (is_open ? below : 0);
		}
		if (previous)
		{
			pdf_dict_put_drop(ctx, to, PDF_NAME(Last), new_reference(ctx, c, previous_num));
			pdf_update_object(ctx, c->dst, previous_num, previous);
		}
	}
	fz_always(ctx)
	{
		pdf_drop_obj(ctx, previous);
		pdf_drop_obj(ctx, copy);
	}
	fz_catch(ctx)
		fz_rethrow(ctx);
	return visible;
}

/*
 * Puts the bookmarks of the source under one closed heading between the top-level bookmarks around the new
 * pages. `behind`: index of the first old page behind the new ones.
 */
static void copy_outline(fz_context *ctx, copier *c, const char *title, int behind, int first_page)
{
	pdf_obj *from = pdf_dict_getp(ctx, pdf_trailer(ctx, c->src), "Root/Outlines");
	pdf_obj *heading = NULL, *heading_ref = NULL, *next = NULL, *previous = NULL;

	if (!pdf_dict_get(ctx, from, PDF_NAME(First)))
		return;
	fz_var(heading);
	fz_var(heading_ref);
	fz_var(next);
	fz_var(previous);
	fz_try(ctx)
	{
		pdf_obj *root = pdf_dict_get(ctx, pdf_trailer(ctx, c->dst), PDF_NAME(Root));
		pdf_obj *outlines, *item, *dest;
		int num = pdf_create_object(ctx, c->dst);
		int below, steps;
		heading = pdf_new_dict(ctx, c->dst, 8);
		heading_ref = new_reference(ctx, c, num);
		below = copy_bookmarks(ctx, c, from, heading, num, 0);
		if (below)
		{
			outlines = pdf_dict_get(ctx, root, PDF_NAME(Outlines));
			if (!pdf_is_dict(ctx, outlines))
			{
				pdf_obj *new_outlines = pdf_add_new_dict(ctx, c->dst, 4);
				pdf_dict_put_drop(ctx, root, PDF_NAME(Outlines), new_outlines);
				outlines = pdf_dict_get(ctx, root, PDF_NAME(Outlines));
				pdf_dict_put(ctx, outlines, PDF_NAME(Type), PDF_NAME(Outlines));
			}
			item = pdf_dict_get(ctx, outlines, PDF_NAME(First));
			for (steps = 0; pdf_is_dict(ctx, item) && steps < c->len + 100000; steps++)
			{
				pdf_obj *page = pdf_array_get(ctx, kk_item_dest(ctx, c->dst, item), 0);
				if (page && pdf_is_dict(ctx, page) && pdf_lookup_page_number(ctx, c->dst, page) >= behind)
				{
					next = pdf_keep_obj(ctx, item);
					break;
				}
				pdf_drop_obj(ctx, previous);
				previous = pdf_keep_obj(ctx, item);
				item = pdf_dict_get(ctx, item, PDF_NAME(Next));
			}

			pdf_dict_put_text_string(ctx, heading, PDF_NAME(Title), title);
			dest = pdf_dict_put_array(ctx, heading, PDF_NAME(Dest), 2);
			pdf_array_push_drop(ctx, dest, new_reference(ctx, c, first_page));
			pdf_array_push(ctx, dest, PDF_NAME(Fit));
			pdf_dict_put_int(ctx, heading, PDF_NAME(Count), -below);
			pdf_dict_put(ctx, heading, PDF_NAME(Parent), outlines);
			if (previous)
				pdf_dict_put(ctx, heading, PDF_NAME(Prev), previous);
			if (next)
				pdf_dict_put(ctx, heading, PDF_NAME(Next), next);
			pdf_update_object(ctx, c->dst, num, heading);
			pdf_dict_put(ctx, previous ? previous : outlines, previous ? PDF_NAME(Next) : PDF_NAME(First), heading_ref);
			pdf_dict_put(ctx, next ? next : outlines, next ? PDF_NAME(Prev) : PDF_NAME(Last), heading_ref);
			pdf_dict_put_int(ctx, outlines, PDF_NAME(Count), abs(pdf_dict_get_int(ctx, outlines, PDF_NAME(Count))) + 1);
		}
	}
	fz_always(ctx)
	{
		pdf_drop_obj(ctx, heading);
		pdf_drop_obj(ctx, heading_ref);
		pdf_drop_obj(ctx, next);
		pdf_drop_obj(ctx, previous);
	}
	fz_catch(ctx)
		fz_rethrow(ctx);
}

/* ---- the operation ---- */

/*
 * Copies `n` pages of `src` in front of page `at`. `base`: result of kk_attach_file() for the file `src` was
 * opened from, or 0 to copy all contents into memory. `title`: heading for the bookmarks of the source.
 */
int kk_copy_pages(fz_context *ctx, pdf_document *dst, int at, pdf_document *src, int64_t base, const int *pages, int n, const char *title)
{
	copier *c = NULL;
	fz_var(c);
	fz_try(ctx)
	{
		int old_count = pdf_count_pages(ctx, dst);
		int first_page;
		c = fz_malloc_struct(ctx, copier);
		c->dst = dst;
		c->src = src;
		c->own_length = kk_own_length(src);
		c->base = src->crypt || dst->crypt ? 0 : base;
		c->len = pdf_xref_len(ctx, src);
		c->map = fz_calloc(ctx, c->len, sizeof(int));
		c->wanted = fz_calloc(ctx, c->len, 1);
		c->listed = fz_calloc(ctx, c->len, 1);

		at = fz_clampi(at, 0, old_count);
		copy_pages(ctx, c, pages, n, at);
		copy_layers(ctx, c);
		copy_fields(ctx, c, pages, n);
		first_page = pdf_to_num(ctx, pdf_lookup_page_obj(ctx, dst, at));
		copy_outline(ctx, c, title, at + n, first_page);
		finish_queue(ctx, c);
	}
	fz_always(ctx)
		if (c)
		{
			fz_free(ctx, c->map);
			fz_free(ctx, c->wanted);
			fz_free(ctx, c->listed);
			fz_free(ctx, c->queue);
			fz_free(ctx, c);
		}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}
