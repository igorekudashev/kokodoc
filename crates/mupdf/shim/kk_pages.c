/* Changing the list of pages: removing, moving and inserting, with page labels, bookmarks and form fields. */

#include "kk.h"
#include "kk_pages.h"

#include <stdlib.h>
#include <string.h>

/* ---- page tree ---- */

/* The same rule as in pdf_lookup_page_loc(), so that page numbers mean the same thing everywhere. */
static int is_branch(fz_context *ctx, pdf_obj *node)
{
	pdf_obj *type = pdf_dict_get(ctx, node, PDF_NAME(Type));
	if (type)
		return pdf_name_eq(ctx, type, PDF_NAME(Pages));
	return pdf_dict_get(ctx, node, PDF_NAME(Kids)) && !pdf_dict_get(ctx, node, PDF_NAME(MediaBox));
}

typedef struct
{
	const uint8_t *marked; /* one byte per page */
	int count;
	int index; /* of the page reached */
	uint8_t *gone; /* one byte per object number: removed pages */
	int len;
} removal;

/* Rebuilds lists of children without the marked pages. Returns the number of pages removed below the node. */
static int remove_below(fz_context *ctx, pdf_document *doc, pdf_obj *node, removal *r, int depth)
{
	pdf_obj *kids = pdf_dict_get(ctx, node, PDF_NAME(Kids));
	int below = pdf_dict_get_int(ctx, node, PDF_NAME(Count));
	int n = pdf_array_len(ctx, kids);
	pdf_obj *rest = NULL;
	int removed = 0, i;

	if (depth > KK_MAX_DEPTH)
		fz_throw(ctx, FZ_ERROR_FORMAT, "the page tree is too deep");
	if (below > 0 && below <= r->count - r->index && !memchr(r->marked + r->index, 1, below))
	{
		r->index += below;
		return 0;
	}

	fz_var(rest);
	fz_var(removed);
	fz_try(ctx)
	{
		rest = pdf_new_array(ctx, doc, n);
		for (i = 0; i < n; i++)
		{
			pdf_obj *kid = pdf_array_get(ctx, kids, i);
			if (is_branch(ctx, kid))
			{
				int gone = remove_below(ctx, doc, kid, r, depth + 1);
				removed += gone;
				if (gone && pdf_dict_get_int(ctx, kid, PDF_NAME(Count)) <= 0)
					continue;
			}
			else
			{
				int num = pdf_to_num(ctx, kid);
				int page = r->index++;
				if (page < r->count && r->marked[page])
				{
					if (num > 0 && num < r->len)
						r->gone[num] = 1;
					removed++;
					continue;
				}
			}
			pdf_array_push(ctx, rest, kid);
		}
		if (removed)
		{
			pdf_dict_put(ctx, node, PDF_NAME(Kids), rest);
			pdf_dict_put_int(ctx, node, PDF_NAME(Count), below - removed);
		}
	}
	fz_always(ctx)
		pdf_drop_obj(ctx, rest);
	fz_catch(ctx)
		fz_rethrow(ctx);
	return removed;
}

static pdf_obj *page_tree(fz_context *ctx, pdf_document *doc)
{
	pdf_obj *root = pdf_dict_getp(ctx, pdf_trailer(ctx, doc), "Root/Pages");
	if (!pdf_is_dict(ctx, root))
		fz_throw(ctx, FZ_ERROR_FORMAT, "cannot find page tree");
	return root;
}

void kk_find_place(fz_context *ctx, pdf_document *doc, int at, pdf_obj **parent, int *position)
{
	int count = pdf_count_pages(ctx, doc);
	if (count == 0)
	{
		*parent = page_tree(ctx, doc);
		*position = 0;
	}
	else if (at >= count)
	{
		pdf_lookup_page_loc(ctx, doc, count - 1, parent, position);
		++*position;
	}
	else
		pdf_lookup_page_loc(ctx, doc, fz_maxi(at, 0), parent, position);
}

void kk_add_kids(fz_context *ctx, pdf_document *doc, pdf_obj *parent, int position, pdf_obj **pages, int n)
{
	pdf_obj *old = pdf_dict_get(ctx, parent, PDF_NAME(Kids));
	int len = pdf_array_len(ctx, old);
	pdf_obj *kids = pdf_new_array(ctx, doc, len + n);

	/* One new list instead of many insertions: those would copy the list for every page. */
	fz_try(ctx)
	{
		pdf_obj *node;
		int i, k, depth = 0;
		for (i = 0; i <= len; i++)
		{
			if (i == position)
				for (k = 0; k < n; k++)
					pdf_array_push(ctx, kids, pages[k]);
			if (i < len)
				pdf_array_push(ctx, kids, pdf_array_get(ctx, old, i));
		}
		pdf_dict_put(ctx, parent, PDF_NAME(Kids), kids);
		for (node = parent; node && depth < KK_MAX_DEPTH; node = pdf_dict_get(ctx, node, PDF_NAME(Parent)), depth++)
			pdf_dict_put_int(ctx, node, PDF_NAME(Count), pdf_dict_get_int(ctx, node, PDF_NAME(Count)) + n);
	}
	fz_always(ctx)
		pdf_drop_obj(ctx, kids);
	fz_catch(ctx)
		fz_rethrow(ctx);
}

void kk_shield_page(fz_context *ctx, pdf_obj *page, pdf_obj *parent)
{
	if (!pdf_dict_get(ctx, page, PDF_NAME(MediaBox)))
		pdf_dict_put_rect(ctx, page, PDF_NAME(MediaBox), fz_make_rect(0, 0, 612, 792));
	if (!pdf_dict_get(ctx, page, PDF_NAME(CropBox)) && pdf_dict_get_inheritable(ctx, parent, PDF_NAME(CropBox)))
		pdf_dict_put_drop(ctx, page, PDF_NAME(CropBox), pdf_deep_copy_obj(ctx, pdf_dict_get(ctx, page, PDF_NAME(MediaBox))));
	if (!pdf_dict_get(ctx, page, PDF_NAME(Rotate)) && pdf_dict_get_inheritable(ctx, parent, PDF_NAME(Rotate)))
		pdf_dict_put_int(ctx, page, PDF_NAME(Rotate), 0);
	if (!pdf_dict_get(ctx, page, PDF_NAME(Resources)))
		pdf_dict_put_dict(ctx, page, PDF_NAME(Resources), 1);
}

/* ---- page labels: a list of rules "from this page on" ---- */

static void collect_labels(fz_context *ctx, pdf_obj *node, pdf_obj *rules, int depth)
{
	pdf_obj *nums = pdf_dict_get(ctx, node, PDF_NAME(Nums));
	pdf_obj *kids = pdf_dict_get(ctx, node, PDF_NAME(Kids));
	int i, n = pdf_array_len(ctx, nums);
	for (i = 0; i + 1 < n; i += 2)
	{
		pdf_array_push(ctx, rules, pdf_array_get(ctx, nums, i));
		pdf_array_push(ctx, rules, pdf_array_get(ctx, nums, i + 1));
	}
	n = depth < KK_MAX_DEPTH ? pdf_array_len(ctx, kids) : 0;
	for (i = 0; i < n; i++)
		collect_labels(ctx, pdf_array_get(ctx, kids, i), rules, depth + 1);
}

void kk_move_labels(fz_context *ctx, pdf_document *doc, const uint8_t *marked, int count, int at, int inserted)
{
	pdf_obj *labels = pdf_dict_getp(ctx, pdf_trailer(ctx, doc), "Root/PageLabels");
	pdf_obj *old = NULL, *moved = NULL;

	if (!labels)
		return;
	fz_var(old);
	fz_var(moved);
	fz_try(ctx)
	{
		int i, n, page = 0, removed = 0;
		old = pdf_new_array(ctx, doc, 8);
		moved = pdf_new_array(ctx, doc, 8);
		collect_labels(ctx, labels, old, 0);
		n = pdf_array_len(ctx, old);
		if (inserted && at == 0)
		{
			/* New pages in front of everything get plain numbers. */
			pdf_obj *plain;
			pdf_array_push_int(ctx, moved, 0);
			plain = pdf_array_push_dict(ctx, moved, 1);
			pdf_dict_put(ctx, plain, PDF_NAME(S), PDF_NAME(D));
		}
		for (i = 0; i < n; i += 2)
		{
			int start = pdf_array_get_int(ctx, old, i);
			if (marked)
			{
				int end = i + 2 < n ? pdf_array_get_int(ctx, old, i + 2) : count;
				int before;
				for (; page < start && page < count; page++)
					removed += marked[page];
				before = removed;
				for (; page < end && page < count; page++)
					removed += marked[page];
				if (removed - before >= end - start)
					continue; /* no page is left for this rule */
				start -= before;
			}
			else if (start >= at)
				start += inserted;
			pdf_array_push_int(ctx, moved, start);
			pdf_array_push(ctx, moved, pdf_array_get(ctx, old, i + 1));
		}
		pdf_dict_del(ctx, labels, PDF_NAME(Kids));
		pdf_dict_del(ctx, labels, PDF_NAME(Limits));
		pdf_dict_put(ctx, labels, PDF_NAME(Nums), moved);
	}
	fz_always(ctx)
	{
		pdf_drop_obj(ctx, old);
		pdf_drop_obj(ctx, moved);
	}
	fz_catch(ctx)
		fz_rethrow(ctx);
}

/* ---- bookmarks ---- */

pdf_obj *kk_item_dest(fz_context *ctx, pdf_document *doc, pdf_obj *item)
{
	pdf_obj *dest = pdf_dict_get(ctx, item, PDF_NAME(Dest));
	if (!dest)
	{
		pdf_obj *action = pdf_dict_get(ctx, item, PDF_NAME(A));
		if (pdf_name_eq(ctx, pdf_dict_get(ctx, action, PDF_NAME(S)), PDF_NAME(GoTo)))
			dest = pdf_dict_get(ctx, action, PDF_NAME(D));
	}
	if (pdf_is_name(ctx, dest) || pdf_is_string(ctx, dest))
		dest = pdf_lookup_dest(ctx, doc, dest);
	if (pdf_is_dict(ctx, dest))
		dest = pdf_dict_get(ctx, dest, PDF_NAME(D));
	return pdf_is_array(ctx, dest) ? dest : NULL;
}

static void put_or_delete(fz_context *ctx, pdf_obj *dict, pdf_obj *key, pdf_obj *value)
{
	if (value)
		pdf_dict_put(ctx, dict, key, value);
	else
		pdf_dict_del(ctx, dict, key);
}

/*
 * Removes the bookmarks below `parent` that lead to removed pages. A bookmark that still has others below it
 * stays as a heading. Returns how many items are visible when `parent` is open.
 */
static int prune_bookmarks(fz_context *ctx, pdf_document *doc, pdf_obj *parent, const removal *r, uint8_t *visited, int depth)
{
	/* Own references: the links between items change while this runs. */
	pdf_obj *item = pdf_keep_obj(ctx, pdf_dict_get(ctx, parent, PDF_NAME(First)));
	pdf_obj *previous = NULL, *next = NULL;
	int visible = 0;

	fz_var(item);
	fz_var(previous);
	fz_var(next);
	fz_var(visible);
	fz_try(ctx)
	{
		int old_count;
		while (pdf_is_dict(ctx, item))
		{
			int num = pdf_to_num(ctx, item);
			int below, target;
			if (num <= 0 || num >= r->len || visited[num] || depth > KK_MAX_DEPTH)
				break;
			visited[num] = 1;
			next = pdf_keep_obj(ctx, pdf_dict_get(ctx, item, PDF_NAME(Next)));
			below = prune_bookmarks(ctx, doc, item, r, visited, depth + 1);
			target = pdf_to_num(ctx, pdf_array_get(ctx, kk_item_dest(ctx, doc, item), 0));
			if (target > 0 && target < r->len && r->gone[target])
			{
				if (below == 0)
				{
					put_or_delete(ctx, previous ? previous : parent, previous ? PDF_NAME(Next) : PDF_NAME(First), next);
					if (next)
						put_or_delete(ctx, next, PDF_NAME(Prev), previous);
					else
						put_or_delete(ctx, parent, PDF_NAME(Last), previous);
					pdf_drop_obj(ctx, item);
					item = next;
					next = NULL;
					continue;
				}
				pdf_dict_del(ctx, item, PDF_NAME(Dest));
				pdf_dict_del(ctx, item, PDF_NAME(A));
			}
			visible += 1 + (pdf_dict_get_int(ctx, item, PDF_NAME(Count)) > 0 ? below : 0);
			pdf_drop_obj(ctx, previous);
			previous = item;
			item = next;
			next = NULL;
		}
		old_count = pdf_dict_get_int(ctx, parent, PDF_NAME(Count));
		if (old_count != 0 && abs(old_count) != visible)
		{
			if (visible)
				pdf_dict_put_int(ctx, parent, PDF_NAME(Count), old_count > 0 ? visible : -visible);
			else
				pdf_dict_del(ctx, parent, PDF_NAME(Count));
		}
	}
	fz_always(ctx)
	{
		pdf_drop_obj(ctx, item);
		pdf_drop_obj(ctx, previous);
		pdf_drop_obj(ctx, next);
	}
	fz_catch(ctx)
		fz_rethrow(ctx);
	return visible;
}

/* ---- form fields ---- */

/* Takes the field of a removed page out of the form, together with parents that become empty. */
static void detach_field(fz_context *ctx, pdf_document *doc, pdf_obj *field)
{
	int depth;
	for (depth = 0; depth < KK_MAX_DEPTH; depth++)
	{
		pdf_obj *parent = pdf_dict_get(ctx, field, PDF_NAME(Parent));
		pdf_obj *list = parent ? pdf_dict_get(ctx, parent, PDF_NAME(Kids)) :
			pdf_dict_getp(ctx, pdf_trailer(ctx, doc), "Root/AcroForm/Fields");
		int num = pdf_to_num(ctx, field);
		int i, n = pdf_array_len(ctx, list);
		for (i = 0; i < n; i++)
			if (num > 0 && pdf_to_num(ctx, pdf_array_get(ctx, list, i)) == num)
			{
				pdf_array_delete(ctx, list, i);
				break;
			}
		if (!parent || pdf_array_len(ctx, pdf_dict_get(ctx, parent, PDF_NAME(Kids))) > 0)
			return;
		field = parent;
	}
}

static void detach_fields_of_page(fz_context *ctx, pdf_document *doc, int num)
{
	pdf_obj *page = pdf_load_object(ctx, doc, num);
	fz_try(ctx)
	{
		pdf_obj *annots = pdf_dict_get(ctx, page, PDF_NAME(Annots));
		int i, n = pdf_array_len(ctx, annots);
		for (i = 0; i < n; i++)
		{
			pdf_obj *annot = pdf_array_get(ctx, annots, i);
			if (pdf_name_eq(ctx, pdf_dict_get(ctx, annot, PDF_NAME(Subtype)), PDF_NAME(Widget)))
				detach_field(ctx, doc, annot);
		}
	}
	fz_always(ctx)
		pdf_drop_obj(ctx, page);
	fz_catch(ctx)
		fz_rethrow(ctx);
}

/* ---- operations ---- */

/* Removes the marked pages; `marked` has one byte per page. */
int kk_remove_pages(fz_context *ctx, pdf_document *doc, const uint8_t *marked, int count)
{
	removal r = { marked, count, 0, NULL, 0 };
	uint8_t *visited = NULL;
	fz_var(r);
	fz_var(visited);
	fz_try(ctx)
	{
		pdf_obj *outlines = pdf_dict_getp(ctx, pdf_trailer(ctx, doc), "Root/Outlines");
		int num;
		r.len = pdf_xref_len(ctx, doc);
		r.gone = fz_calloc(ctx, r.len, 1);
		remove_below(ctx, doc, page_tree(ctx, doc), &r, 0);
		kk_move_labels(ctx, doc, marked, count, 0, 0);
		if (outlines)
		{
			visited = fz_calloc(ctx, r.len, 1);
			prune_bookmarks(ctx, doc, outlines, &r, visited, 0);
		}
		if (pdf_dict_getp(ctx, pdf_trailer(ctx, doc), "Root/AcroForm/Fields"))
			for (num = 1; num < r.len; num++)
				if (r.gone[num])
					detach_fields_of_page(ctx, doc, num);
	}
	fz_always(ctx)
	{
		fz_free(ctx, r.gone);
		fz_free(ctx, visited);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

static void keep_inherited(fz_context *ctx, pdf_obj *page, pdf_obj *key)
{
	if (!pdf_dict_get(ctx, page, key))
	{
		/* A copy: the same dictionary in two places would be changed in both. */
		pdf_obj *value = pdf_dict_get_inheritable(ctx, page, key);
		if (value)
			pdf_dict_put_drop(ctx, page, key, pdf_deep_copy_obj(ctx, value));
	}
}

/* Moves the marked pages, in their order, in front of page `before` (counted before the move). */
int kk_move_pages(fz_context *ctx, pdf_document *doc, const uint8_t *marked, int count, int before)
{
	removal r = { marked, count, 0, NULL, 0 };
	pdf_obj **pages = NULL;
	int n = 0;
	fz_var(r);
	fz_var(pages);
	fz_var(n);
	fz_try(ctx)
	{
		pdf_obj *parent;
		int i, position, at = before;

		r.len = pdf_xref_len(ctx, doc);
		r.gone = fz_calloc(ctx, r.len, 1);
		pages = fz_calloc(ctx, count, sizeof *pages);
		for (i = 0; i < count; i++)
			if (marked[i])
			{
				int num = pdf_to_num(ctx, pdf_lookup_page_obj(ctx, doc, i));
				if (num <= 0)
					fz_throw(ctx, FZ_ERROR_FORMAT, "page %d is not an object of its own", i + 1);
				pages[n] = pdf_new_indirect(ctx, doc, num, 0);
				n++;
				at -= i < before;
			}
		/* Inherited attributes stay with the page: it may get another parent. */
		for (i = 0; i < n; i++)
		{
			keep_inherited(ctx, pages[i], PDF_NAME(MediaBox));
			keep_inherited(ctx, pages[i], PDF_NAME(CropBox));
			keep_inherited(ctx, pages[i], PDF_NAME(Rotate));
			keep_inherited(ctx, pages[i], PDF_NAME(Resources));
		}

		remove_below(ctx, doc, page_tree(ctx, doc), &r, 0);
		kk_move_labels(ctx, doc, marked, count, 0, 0);
		kk_find_place(ctx, doc, at, &parent, &position);
		for (i = 0; i < n; i++)
			if (pdf_to_num(ctx, pdf_dict_get(ctx, pages[i], PDF_NAME(Parent))) != pdf_to_num(ctx, parent))
			{
				kk_shield_page(ctx, pages[i], parent);
				pdf_dict_put(ctx, pages[i], PDF_NAME(Parent), parent);
			}
		kk_add_kids(ctx, doc, parent, position, pages, n);
		kk_move_labels(ctx, doc, NULL, 0, at, n);
	}
	fz_always(ctx)
	{
		int i;
		for (i = 0; i < n; i++)
			pdf_drop_obj(ctx, pages[i]);
		fz_free(ctx, pages);
		fz_free(ctx, r.gone);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* Inserts new page objects in front of page `at`. */
int kk_insert_pages(fz_context *ctx, pdf_document *doc, int at, pdf_obj **pages, int n)
{
	fz_try(ctx)
	{
		pdf_obj *parent;
		int i, position;
		kk_find_place(ctx, doc, at, &parent, &position);
		for (i = 0; i < n; i++)
		{
			kk_shield_page(ctx, pages[i], parent);
			pdf_dict_put(ctx, pages[i], PDF_NAME(Parent), parent);
		}
		kk_add_kids(ctx, doc, parent, position, pages, n);
		kk_move_labels(ctx, doc, NULL, 0, at, n);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/*
 * Empties page objects that are no longer in the page tree. Bookmarks, links and fields may still refer to
 * them, and a complete save would keep the contents of deleted pages because of that. Only for copies that
 * are about to be saved.
 */
int kk_forget_removed_pages(fz_context *ctx, pdf_document *doc)
{
	uint8_t *in_use = NULL;
	fz_var(in_use);
	/* As in kk_save_full(): damaged objects must not make MuPDF read the file again. */
	doc->repair_attempted = 1;
	fz_try(ctx)
	{
		int len = pdf_xref_len(ctx, doc);
		int i, num, count = pdf_count_pages(ctx, doc);
		in_use = fz_calloc(ctx, len, 1);
		for (i = 0; i < count; i++)
		{
			num = pdf_to_num(ctx, pdf_lookup_page_obj(ctx, doc, i));
			if (num > 0 && num < len)
				in_use[num] = 1;
		}
		for (num = 1; num < len; num++)
		{
			pdf_obj *obj = NULL;
			if (in_use[num])
				continue;
			fz_var(obj);
			fz_try(ctx)
				obj = pdf_load_object(ctx, doc, num);
			fz_catch(ctx)
				fz_ignore_error(ctx); /* a free or damaged object */
			if (pdf_name_eq(ctx, pdf_dict_get(ctx, obj, PDF_NAME(Type)), PDF_NAME(Page)))
				pdf_update_object(ctx, doc, num, PDF_NULL);
			pdf_drop_obj(ctx, obj);
		}
	}
	fz_always(ctx)
		fz_free(ctx, in_use);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- images ---- */

/* Compresses RGB samples as JPEG. */
int kk_encode_jpeg(fz_context *ctx, const uint8_t *rgb, int width, int height, int quality, kk_bytes *out)
{
	fz_pixmap *pixmap = NULL;
	fz_buffer *buf = NULL;
	fz_var(pixmap);
	fz_var(buf);
	fz_try(ctx)
	{
		pixmap = fz_new_pixmap_with_data(ctx, fz_device_rgb(ctx), width, height, NULL, 0, width * 3, (unsigned char *)rgb);
		buf = fz_new_buffer_from_pixmap_as_jpeg(ctx, pixmap, fz_default_color_params, quality, 0);
		kk_bytes_from_buffer(ctx, out, buf);
	}
	fz_always(ctx)
	{
		fz_drop_buffer(ctx, buf);
		fz_drop_pixmap(ctx, pixmap);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

typedef struct
{
	int width, height; /* pixels as stored */
	int xres, yres; /* dots per inch; 96 when the file does not say */
	fz_matrix orientation; /* turns the stored picture upright; unit square, y down */
} kk_image_info;

/* Adds a picture file (JPEG, PNG and others) as an image object. JPEG data is stored unchanged. */
int kk_add_image(fz_context *ctx, pdf_document *doc, const uint8_t *data, size_t len, pdf_obj **out, kk_image_info *info)
{
	fz_buffer *buf = NULL;
	fz_image *image = NULL;
	fz_var(buf);
	fz_var(image);
	fz_try(ctx)
	{
		buf = fz_new_buffer_from_copied_data(ctx, data, len);
		image = fz_new_image_from_buffer(ctx, buf);
		info->width = image->w;
		info->height = image->h;
		fz_image_resolution(image, &info->xres, &info->yres);
		info->orientation = fz_image_orientation_matrix(ctx, image);
		if (out)
		{
			/* MuPDF remembers objects it has added, even if an undo has taken them away since. */
			pdf_drop_resource_tables(ctx, doc);
			memset(&doc->resources, 0, sizeof doc->resources);
			*out = pdf_add_image(ctx, doc, image);
		}
	}
	fz_always(ctx)
	{
		fz_drop_image(ctx, image);
		fz_drop_buffer(ctx, buf);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}
