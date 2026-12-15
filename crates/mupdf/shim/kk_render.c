/* Page geometry, display lists, rasterisation, text extraction, outline and links. */

#include "kk.h"

#include <stdlib.h>
#include <string.h>

/* ---- page geometry ---- */

int kk_count_pages(fz_context *ctx, pdf_document *doc, int *out)
{
	KK_RUN(ctx, *out = pdf_count_pages(ctx, doc));
}

typedef struct
{
	int object; /* object number of the page dictionary */
	int rotate; /* 0, 90, 180, 270 */
	float width, height; /* visible size in points, rotation applied */
	fz_matrix to_view; /* PDF user space -> view space (origin top left, y down) */
} kk_page_info;

static void page_info(fz_context *ctx, pdf_obj *page, kk_page_info *out)
{
	fz_rect box;
	fz_matrix ctm;
	int rotate;

	pdf_page_obj_transform(ctx, page, &box, &ctm);
	box = fz_transform_rect(box, ctm);
	rotate = pdf_dict_get_inheritable_int(ctx, page, PDF_NAME(Rotate)) % 360;
	if (rotate < 0)
		rotate += 360;
	out->object = pdf_to_num(ctx, page);
	out->rotate = 90 * ((rotate + 45) / 90) % 360;
	out->width = box.x1 - box.x0;
	out->height = box.y1 - box.y0;
	out->to_view = ctm;
}

/* Fills `out` for pages [first, first + count). A missing page gets a placeholder without an object number. */
int kk_page_infos(fz_context *ctx, pdf_document *doc, int first, int count, kk_page_info *out)
{
	int i;
	for (i = 0; i < count; i++)
	{
		fz_try(ctx)
		{
			pdf_obj *page = pdf_lookup_page_obj(ctx, doc, first + i);
			if (!pdf_is_dict(ctx, page))
				fz_throw(ctx, FZ_ERROR_FORMAT, "page is missing");
			page_info(ctx, page, &out[i]);
		}
		fz_catch(ctx)
		{
			kk_fail(ctx);
			memset(&out[i], 0, sizeof out[i]);
			out[i].width = 612;
			out[i].height = 792;
			out[i].to_view = fz_make_matrix(1, 0, 0, -1, 0, 792);
		}
	}
	return KK_OK;
}

/* ---- display lists ---- */

/* What a list consists of: decides how the page is split between threads. */
typedef struct
{
	uint32_t paths;
	uint32_t texts;
	uint32_t images;
	uint32_t shades;
	uint64_t image_pixels; /* total source pixels of all image draws */
	uint64_t largest_image; /* pixels of the largest one */
	uint64_t memory; /* approximate size of the list and the images it holds */
} kk_list_stats;

typedef struct
{
	fz_device super;
	fz_context *ctx;
	kk_list_stats *stats;
} stats_device;

static void stats_fill_path(fz_context *ctx, fz_device *dev, const fz_path *path, int even_odd, fz_matrix ctm, fz_colorspace *cs, const float *color, float alpha, fz_color_params cp)
{
	((stats_device *)dev)->stats->paths++;
}

static void stats_stroke_path(fz_context *ctx, fz_device *dev, const fz_path *path, const fz_stroke_state *stroke, fz_matrix ctm, fz_colorspace *cs, const float *color, float alpha, fz_color_params cp)
{
	((stats_device *)dev)->stats->paths++;
}

static void stats_fill_text(fz_context *ctx, fz_device *dev, const fz_text *text, fz_matrix ctm, fz_colorspace *cs, const float *color, float alpha, fz_color_params cp)
{
	((stats_device *)dev)->stats->texts++;
}

static void stats_fill_shade(fz_context *ctx, fz_device *dev, fz_shade *shade, fz_matrix ctm, float alpha, fz_color_params cp)
{
	((stats_device *)dev)->stats->shades++;
}

static void count_image(fz_device *dev, fz_image *image)
{
	kk_list_stats *s = ((stats_device *)dev)->stats;
	s->images++;
	s->image_pixels += (uint64_t)image->w * image->h;
	if ((uint64_t)image->w * image->h > s->largest_image)
		s->largest_image = (uint64_t)image->w * image->h;
	s->memory += fz_image_size(((stats_device *)dev)->ctx, image);
}

static void stats_fill_image(fz_context *ctx, fz_device *dev, fz_image *image, fz_matrix ctm, float alpha, fz_color_params cp)
{
	count_image(dev, image);
}

static void stats_fill_image_mask(fz_context *ctx, fz_device *dev, fz_image *image, fz_matrix ctm, fz_colorspace *cs, const float *color, float alpha, fz_color_params cp)
{
	count_image(dev, image);
}

static void collect_stats(fz_context *ctx, fz_display_list *list, kk_list_stats *stats)
{
	stats_device *dev = NULL;
	fz_var(dev);
	memset(stats, 0, sizeof *stats);
	fz_try(ctx)
	{
		dev = fz_new_derived_device(ctx, stats_device);
		dev->ctx = ctx;
		dev->stats = stats;
		dev->super.fill_path = stats_fill_path;
		dev->super.stroke_path = stats_stroke_path;
		dev->super.fill_text = stats_fill_text;
		dev->super.fill_shade = stats_fill_shade;
		dev->super.fill_image = stats_fill_image;
		dev->super.fill_image_mask = stats_fill_image_mask;
		fz_run_display_list(ctx, list, &dev->super, fz_identity, fz_infinite_rect, NULL);
		fz_close_device(ctx, &dev->super);
	}
	fz_always(ctx)
		fz_drop_device(ctx, &dev->super);
	fz_catch(ctx)
		fz_ignore_error(ctx);
	/* Nodes are variable sized; 200 bytes per drawing call is a good average for CAD files. */
	stats->memory += 4096 + 200 * ((uint64_t)stats->paths + stats->texts + stats->images + stats->shades);
}

#define KK_LIST_ANNOTS 1 /* draw annotations */
#define KK_LIST_WIDGETS 2 /* draw form fields */

/* Interprets a page into a display list that any thread can rasterise. */
int kk_page_list(fz_context *ctx, pdf_document *doc, int index, int flags, fz_cookie *cookie, fz_display_list **out, kk_list_stats *stats)
{
	pdf_page *page = NULL;
	fz_display_list *list = NULL;
	fz_device *dev = NULL;

	fz_var(page);
	fz_var(list);
	fz_var(dev);

	fz_try(ctx)
	{
		/* Looks that MuPDF has made up for fields without one; they may show an old value by now. */
		if (doc->journal && doc->local_xref)
			pdf_drop_local_xref_and_resources(ctx, doc);
		page = pdf_load_page(ctx, doc, index);
		list = fz_new_display_list(ctx, pdf_bound_page(ctx, page, FZ_CROP_BOX));
		dev = fz_new_list_device(ctx, list);
		pdf_run_page_contents(ctx, page, dev, fz_identity, cookie);
		if (flags & KK_LIST_ANNOTS)
			pdf_run_page_annots(ctx, page, dev, fz_identity, cookie);
		if (flags & KK_LIST_WIDGETS)
			pdf_run_page_widgets(ctx, page, dev, fz_identity, cookie);
		fz_close_device(ctx, dev);
		collect_stats(ctx, list, stats);
	}
	fz_always(ctx)
	{
		fz_drop_device(ctx, dev);
		pdf_drop_page(ctx, page);
	}
	fz_catch(ctx)
	{
		fz_drop_display_list(ctx, list);
		return kk_fail(ctx);
	}
	*out = list;
	return KK_OK;
}

/*
 * Interprets operations that are not part of a page, with the resources they refer to. `ctm` leads from their
 * coordinates to view space.
 */
int kk_content_list(fz_context *ctx, pdf_document *doc, const unsigned char *data, size_t len, pdf_obj *resources, const fz_matrix *ctm, fz_display_list **out, kk_list_stats *stats)
{
	fz_buffer *contents = NULL;
	fz_display_list *list = NULL;
	fz_device *dev = NULL;
	pdf_processor *proc = NULL;

	fz_var(contents);
	fz_var(list);
	fz_var(dev);
	fz_var(proc);

	fz_try(ctx)
	{
		contents = fz_new_buffer_from_copied_data(ctx, data, len);
		list = fz_new_display_list(ctx, fz_infinite_rect);
		dev = fz_new_list_device(ctx, list);
		proc = pdf_new_run_processor(ctx, doc, dev, *ctm, -1, "View", NULL, NULL, NULL, NULL, NULL);
		pdf_process_glyph(ctx, proc, doc, resources, contents);
		pdf_close_processor(ctx, proc);
		fz_close_device(ctx, dev);
		collect_stats(ctx, list, stats);
	}
	fz_always(ctx)
	{
		pdf_drop_processor(ctx, proc);
		fz_drop_device(ctx, dev);
		fz_drop_buffer(ctx, contents);
	}
	fz_catch(ctx)
	{
		fz_drop_display_list(ctx, list);
		return kk_fail(ctx);
	}
	*out = list;
	return KK_OK;
}

void kk_drop_list(fz_context *ctx, fz_display_list *list)
{
	fz_drop_display_list(ctx, list);
}

/* Lines thinner than this (in pixels) are drawn with this width: keeps hairlines of drawings visible. */
void kk_set_min_line_width(fz_context *ctx, float width)
{
	fz_set_graphics_min_line_width(ctx, width);
}

/*
 * Rasterises the pixel rectangle (x, y, w, h) of the page scaled by `ctm` into tightly packed RGBA. The background
 * is opaque white, so premultiplied and straight alpha are the same; or, if `clear` is set, there is none, and the
 * result is premultiplied.
 */
int kk_render(fz_context *ctx, fz_display_list *list, int clear, const fz_matrix *ctm, int x, int y, int w, int h, uint8_t *rgba, fz_cookie *cookie)
{
	fz_pixmap *pix = NULL;
	fz_device *dev = NULL;
	fz_irect box = fz_make_irect(x, y, x + w, y + h);

	fz_var(pix);
	fz_var(dev);

	fz_try(ctx)
	{
		pix = fz_new_pixmap_with_bbox_and_data(ctx, fz_device_rgb(ctx), box, NULL, 1, rgba);
		if (clear)
			fz_clear_pixmap(ctx, pix);
		else
			fz_clear_pixmap_with_value(ctx, pix, 255);
		dev = fz_new_draw_device(ctx, fz_identity, pix);
		fz_run_display_list(ctx, list, dev, *ctm, fz_rect_from_irect(box), cookie);
		fz_close_device(ctx, dev);
	}
	fz_always(ctx)
	{
		fz_drop_device(ctx, dev);
		fz_drop_pixmap(ctx, pix);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- text extraction ---- */

typedef struct
{
	uint32_t c; /* Unicode */
	fz_quad quad; /* view space */
} kk_char;

typedef struct
{
	uint32_t first; /* index of the first character */
	uint32_t count;
	uint32_t block;
	fz_point dir; /* baseline direction */
	fz_rect bbox;
} kk_text_line;

typedef struct
{
	kk_char *chars;
	size_t char_count;
	kk_text_line *lines;
	size_t line_count;
} kk_text;

static void flatten_text(fz_context *ctx, fz_stext_page *page, kk_text *out)
{
	fz_stext_block *block;
	fz_stext_line *line;
	fz_stext_char *ch;
	size_t chars = 0, lines = 0;
	uint32_t block_index = 0;

	for (block = page->first_block; block; block = block->next)
		if (block->type == FZ_STEXT_BLOCK_TEXT)
			for (line = block->u.t.first_line; line; line = line->next)
			{
				lines++;
				for (ch = line->first_char; ch; ch = ch->next)
					chars++;
			}

	out->chars = kk_malloc(ctx, chars * sizeof *out->chars);
	out->lines = kk_malloc(ctx, lines * sizeof *out->lines);
	out->char_count = chars;
	out->line_count = lines;

	chars = lines = 0;
	for (block = page->first_block; block; block = block->next)
	{
		if (block->type != FZ_STEXT_BLOCK_TEXT)
			continue;
		for (line = block->u.t.first_line; line; line = line->next)
		{
			kk_text_line *l = &out->lines[lines++];
			l->first = (uint32_t)chars;
			l->block = block_index;
			l->dir = line->dir;
			l->bbox = line->bbox;
			for (ch = line->first_char; ch; ch = ch->next)
			{
				out->chars[chars].c = (uint32_t)ch->c;
				out->chars[chars].quad = ch->quad;
				chars++;
			}
			l->count = (uint32_t)chars - l->first;
		}
		block_index++;
	}
}

/*
 * Extracts the text of a page directly from the document. Images and shadings are skipped before
 * they are even read from disk, which makes searching scanned archives with a text layer fast.
 */
int kk_page_text(fz_context *ctx, pdf_document *doc, int index, fz_cookie *cookie, kk_text *out)
{
	pdf_obj *obj;
	fz_stext_page *text = NULL;
	fz_device *dev = NULL;
	pdf_processor *proc = NULL;
	fz_stext_options opts = { 0 };
	fz_rect box;
	fz_matrix ctm;

	memset(out, 0, sizeof *out);
	fz_var(text);
	fz_var(dev);
	fz_var(proc);

	fz_try(ctx)
	{
		obj = pdf_lookup_page_obj(ctx, doc, index);
		pdf_page_obj_transform(ctx, obj, &box, &ctm);
		text = fz_new_stext_page(ctx, fz_transform_rect(box, ctm));
		opts.flags = FZ_STEXT_PRESERVE_WHITESPACE;
		dev = fz_new_stext_device(ctx, text, &opts);
		proc = pdf_new_run_processor(ctx, doc, dev, ctm, -1, "View", NULL, NULL, cookie, NULL, NULL);
		proc->op_Do_image = NULL;
		proc->op_sh = NULL;
		pdf_process_contents(ctx, proc, doc, pdf_dict_get_inheritable(ctx, obj, PDF_NAME(Resources)),
			pdf_dict_get(ctx, obj, PDF_NAME(Contents)), cookie, NULL);
		pdf_close_processor(ctx, proc);
		fz_close_device(ctx, dev);
		flatten_text(ctx, text, out);
	}
	fz_always(ctx)
	{
		pdf_drop_processor(ctx, proc);
		fz_drop_device(ctx, dev);
		fz_drop_stext_page(ctx, text);
	}
	fz_catch(ctx)
	{
		free(out->chars);
		free(out->lines);
		memset(out, 0, sizeof *out);
		return kk_fail(ctx);
	}
	return KK_OK;
}

/* ---- outline ---- */

typedef struct
{
	int depth;
	int page; /* -1 when the target is not a page of this document */
	float y; /* distance from the top of the page in points, or a negative value */
	int is_open;
	size_t title; /* offset of a zero-terminated UTF-8 string inside the text block */
} kk_outline_item;

typedef struct
{
	kk_outline_item *items;
	size_t count;
	kk_bytes titles;
} kk_outline;

static size_t count_outline(const fz_outline *node)
{
	size_t n = 0;
	for (; node; node = node->next)
		n += 1 + count_outline(node->down);
	return n;
}

static void flatten_outline(fz_context *ctx, pdf_document *doc, const fz_outline *node, int depth, kk_outline *out, fz_buffer *titles)
{
	for (; node; node = node->next)
	{
		kk_outline_item *item = &out->items[out->count++];
		unsigned char *unused;
		item->depth = depth;
		item->page = node->page.page >= 0 ? fz_page_number_from_location(ctx, &doc->super, node->page) : -1;
		item->y = node->y;
		item->is_open = node->is_open;
		item->title = fz_buffer_storage(ctx, titles, &unused);
		fz_append_string(ctx, titles, node->title ? node->title : "");
		fz_append_byte(ctx, titles, 0);
		flatten_outline(ctx, doc, node->down, depth + 1, out, titles);
	}
}

int kk_load_outline(fz_context *ctx, pdf_document *doc, kk_outline *out)
{
	fz_outline *root = NULL;
	fz_buffer *titles = NULL;

	memset(out, 0, sizeof *out);
	fz_var(root);
	fz_var(titles);
	fz_try(ctx)
	{
		root = pdf_load_outline(ctx, doc);
		titles = fz_new_buffer(ctx, 1024);
		out->items = kk_malloc(ctx, count_outline(root) * sizeof *out->items);
		flatten_outline(ctx, doc, root, 0, out, titles);
		kk_bytes_from_buffer(ctx, &out->titles, titles);
	}
	fz_always(ctx)
	{
		fz_drop_buffer(ctx, titles);
		fz_drop_outline(ctx, root);
	}
	fz_catch(ctx)
	{
		free(out->items);
		memset(out, 0, sizeof *out);
		return kk_fail(ctx);
	}
	return KK_OK;
}

/* ---- links ---- */

typedef struct
{
	fz_rect rect; /* view space */
	int page; /* target page or -1 for an external link */
	float y;
	char uri[512]; /* external links only */
} kk_link;

int kk_page_links(fz_context *ctx, pdf_document *doc, int index, kk_link **out, size_t *count)
{
	pdf_page *page = NULL;
	fz_link *links = NULL, *link;
	size_t n = 0;

	*out = NULL;
	*count = 0;
	fz_var(page);
	fz_var(links);
	fz_try(ctx)
	{
		page = pdf_load_page(ctx, doc, index);
		links = pdf_load_links(ctx, page);
		for (link = links; link; link = link->next)
			n++;
		*out = kk_malloc(ctx, n * sizeof **out);
		for (link = links; link; link = link->next)
		{
			kk_link *l = &(*out)[(*count)++];
			l->rect = link->rect;
			l->page = -1;
			l->y = 0;
			l->uri[0] = 0;
			if (fz_is_external_link(ctx, link->uri))
				fz_strlcpy(l->uri, link->uri, sizeof l->uri);
			else
			{
				fz_link_dest dest = fz_resolve_link_dest(ctx, &doc->super, link->uri);
				l->page = fz_page_number_from_location(ctx, &doc->super, dest.loc);
				l->y = dest.y;
			}
		}
	}
	fz_always(ctx)
	{
		fz_drop_link(ctx, links);
		pdf_drop_page(ctx, page);
	}
	fz_catch(ctx)
	{
		free(*out);
		*out = NULL;
		*count = 0;
		return kk_fail(ctx);
	}
	return KK_OK;
}
