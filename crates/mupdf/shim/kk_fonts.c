/* Fonts as seen by the content editor: decoding shown strings, glyph availability, embedding. */

#include "kk.h"

#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_TRUETYPE_TABLES_H
#include FT_FONT_FORMATS_H

#include <stdlib.h>
#include <string.h>

/*
 * `resources` is the dictionary the font name was looked up in. Type 3 fonts without their own resources
 * use it, and the loaded font is cached for rendering too, so it must not be left out.
 */
int kk_font_load(fz_context *ctx, pdf_document *doc, pdf_obj *dict, pdf_obj *resources, pdf_font_desc **out)
{
	pdf_resource_stack stack = { NULL, resources };
	KK_RUN(ctx, *out = pdf_load_font(ctx, doc, &stack, dict));
}

void kk_font_drop(fz_context *ctx, pdf_font_desc *font)
{
	pdf_drop_font(ctx, font);
}

typedef struct
{
	char name[128]; /* name of the loaded font program */
	float ascent, descent; /* fractions of the font size */
	fz_rect bbox; /* font bounding box in em units */
	int is_mono, is_serif, is_bold, is_italic;
	int is_embedded;
	int is_type3;
	int is_vertical;
	int code_bytes; /* 1 for simple fonts, 2 for most composite fonts */
} kk_font_info;

int kk_font_get_info(fz_context *ctx, pdf_font_desc *font, kk_font_info *out)
{
	fz_try(ctx)
	{
		fz_font *f = font->font;
		memset(out, 0, sizeof *out);
		fz_strlcpy(out->name, fz_font_name(ctx, f), sizeof out->name);
		out->ascent = fz_font_ascender(ctx, f);
		out->descent = fz_font_descender(ctx, f);
		out->bbox = fz_font_bbox(ctx, f);
		out->is_mono = fz_font_is_monospaced(ctx, f) || (font->flags & PDF_FD_FIXED_PITCH) != 0;
		out->is_serif = fz_font_is_serif(ctx, f) || (font->flags & PDF_FD_SERIF) != 0;
		out->is_bold = fz_font_is_bold(ctx, f) || (font->flags & PDF_FD_FORCE_BOLD) != 0;
		out->is_italic = fz_font_is_italic(ctx, f) || (font->flags & PDF_FD_ITALIC) != 0;
		out->is_embedded = font->is_embedded;
		out->is_type3 = fz_font_t3_procs(ctx, f) != NULL;
		out->is_vertical = font->wmode;
		out->code_bytes = font->encoding && font->encoding->codespace_len > 0 ? font->encoding->codespace[0].n : 1;
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

typedef struct
{
	uint32_t code; /* character code as it appears in the string */
	uint32_t cid;
	uint32_t ucs[4]; /* Unicode; ligatures give several values, 0 ends the list */
	uint8_t code_len; /* bytes used in the string */
	uint8_t is_word_space; /* Tw applies: a single-byte code 32 */
	float width; /* horizontal advance for font size 1 */
	float vx, vy, vw; /* vertical writing: origin offset and advance for font size 1 */
} kk_glyph;

/* Letters of the ligatures that have a Unicode character of their own, as in MuPDF's text extraction. */
static int split_ligature(int *ucs)
{
	static const char *letters[] = { "ff", "fi", "fl", "ffi", "ffl", "st", "st" };
	const char *s;
	int n = 0;
	if (ucs[0] < 0xFB00 || ucs[0] > 0xFB06)
		return 1;
	for (s = letters[ucs[0] - 0xFB00]; *s; s++)
		ucs[n++] = *s;
	return n;
}

static void fill_glyph(fz_context *ctx, pdf_font_desc *font, unsigned int code, int code_len, kk_glyph *g)
{
	int cid = pdf_lookup_cmap(font->encoding, code);
	int ucs[PDF_MRANGE_CAP];
	int n = 0, i;

	memset(g, 0, sizeof *g);
	if (cid < 0)
		cid = 0;
	g->code = code;
	g->cid = (uint32_t)cid;
	g->code_len = (uint8_t)code_len;
	g->is_word_space = code == 32 && code_len == 1;

	/* Same order as pdf_show_char() in pdf-op-run.c. */
	if (font->to_unicode)
		n = pdf_lookup_cmap_full(font->to_unicode, cid, ucs);
	if (n == 0 && (size_t)cid < font->cid_to_ucs_len)
	{
		ucs[0] = font->cid_to_ucs[cid];
		n = 1;
	}
	if (n == 0 || (n == 1 && ucs[0] == 0))
	{
		ucs[0] = FZ_REPLACEMENT_CHARACTER;
		n = 1;
	}
	if (n == 1)
		n = split_ligature(ucs);
	for (i = 0; i < n && i < 4; i++)
		g->ucs[i] = (uint32_t)ucs[i];

	g->width = pdf_lookup_hmtx(ctx, font, cid).w * 0.001f;
	if (font->wmode)
	{
		pdf_vmtx v = pdf_lookup_vmtx(ctx, font, cid);
		g->vx = v.x * 0.001f;
		g->vy = v.y * 0.001f;
		g->vw = v.w * 0.001f;
	}
}

/* Splits a shown string into glyphs. `out` must have room for `len` entries. */
int kk_font_decode(fz_context *ctx, pdf_font_desc *font, const uint8_t *s, size_t len, kk_glyph *out, size_t *count)
{
	size_t n = 0;
	fz_try(ctx)
	{
		unsigned char *p = (unsigned char *)s;
		unsigned char *end = p + len;
		while (p < end)
		{
			unsigned int code;
			int w = pdf_decode_cmap(font->encoding, p, end, &code);
			fill_glyph(ctx, font, code, w, &out[n++]);
			p += w;
		}
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	*count = n;
	return KK_OK;
}

/*
 * Lists every character code the font can show (up to two bytes long). Used to find the code of a
 * typed character in an existing font.
 */
int kk_font_code_table(fz_context *ctx, pdf_font_desc *font, kk_glyph **out, size_t *count)
{
	pdf_cmap *cmap = font->encoding;
	size_t cap = 0, n = 0;
	int i;

	*out = NULL;
	*count = 0;
	fz_try(ctx)
	{
		for (i = 0; i < cmap->codespace_len; i++)
			if (cmap->codespace[i].n <= 2)
				cap += (size_t)cmap->codespace[i].high - cmap->codespace[i].low + 1;
		*out = kk_malloc(ctx, cap * sizeof **out);
		for (i = 0; i < cmap->codespace_len; i++)
		{
			unsigned int code;
			if (cmap->codespace[i].n > 2)
				continue;
			for (code = cmap->codespace[i].low; code <= cmap->codespace[i].high; code++)
			{
				if (pdf_lookup_cmap(cmap, code) < 0)
					continue;
				fill_glyph(ctx, font, code, cmap->codespace[i].n, &(*out)[n]);
				if ((*out)[n].ucs[0] != FZ_REPLACEMENT_CHARACTER)
					n++;
			}
		}
	}
	fz_catch(ctx)
	{
		free(*out);
		*out = NULL;
		return kk_fail(ctx);
	}
	*count = n;
	return KK_OK;
}

/* 1 when the font program really contains a visible shape for the CID: subset fonts drop unused ones. */
int kk_font_has_shape(fz_context *ctx, pdf_font_desc *font, int cid)
{
	int result = 0;
	fz_path *path = NULL;
	fz_var(path);
	fz_try(ctx)
	{
		int gid = pdf_font_cid_to_gid(ctx, font, cid);
		if (fz_font_t3_procs(ctx, font->font))
			result = fz_font_t3_procs(ctx, font->font)[gid & 255] != NULL;
		else if (gid > 0)
		{
			path = fz_outline_glyph(ctx, font->font, gid, fz_identity);
			result = path != NULL && !fz_is_empty_rect(fz_bound_path(ctx, path, NULL, fz_identity));
		}
	}
	fz_always(ctx)
		fz_drop_path(ctx, path);
	fz_catch(ctx)
		kk_fail(ctx);
	return result;
}

/* ---- new fonts ---- */

/* A font file opened for measuring and embedding new text. */
int kk_fontfile_open(fz_context *ctx, const char *path, int index, fz_font **out)
{
	KK_RUN(ctx, *out = fz_new_font_from_file(ctx, NULL, path, index, 0));
}

void kk_fontfile_drop(fz_context *ctx, fz_font *font)
{
	fz_drop_font(ctx, font);
}

/* Glyph index (0 when missing) and advance width for font size 1. */
int kk_fontfile_glyph(fz_context *ctx, fz_font *font, int unicode, int *gid, float *advance)
{
	fz_try(ctx)
	{
		*gid = fz_encode_character(ctx, font, unicode);
		*advance = fz_advance_glyph(ctx, font, *gid, 0);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

float kk_fontfile_advance(fz_context *ctx, fz_font *font, int gid)
{
	float advance = 0;
	fz_try(ctx)
		advance = fz_advance_glyph(ctx, font, gid, 0);
	fz_catch(ctx)
		kk_fail(ctx);
	return advance;
}

typedef struct
{
	char postscript_name[128];
	float ascent, descent; /* fractions of the font size */
	fz_rect bbox; /* em units */
	int is_cff; /* OpenType with PostScript outlines */
	int glyph_count;
} kk_fontfile_info;

int kk_fontfile_get_info(fz_context *ctx, fz_font *font, kk_fontfile_info *out)
{
	FT_Face face = font->ft_face;
	const char *name, *p;
	char *q = out->postscript_name;

	memset(out, 0, sizeof *out);
	fz_ft_lock(ctx);
	name = FT_Get_Postscript_Name(face);
	out->is_cff = FT_Get_Sfnt_Table(face, FT_SFNT_HEAD) != NULL && strcmp(FT_Get_Font_Format(face), "CFF") == 0;
	fz_ft_unlock(ctx);
	/* Only characters that are safe inside a PDF name. */
	for (p = name && *name ? name : fz_font_name(ctx, font); *p && q < out->postscript_name + sizeof out->postscript_name - 1; p++)
		if ((*p >= '0' && *p <= '9') || (*p >= 'A' && *p <= 'Z') || (*p >= 'a' && *p <= 'z') || *p == '-')
			*q++ = *p;
	out->ascent = fz_font_ascender(ctx, font);
	out->descent = fz_font_descender(ctx, font);
	out->bbox = fz_font_bbox(ctx, font);
	out->glyph_count = face->num_glyphs;
	return KK_OK;
}

/*
 * Font program that contains only the given glyphs (sorted, starting with 0). Glyph numbers do not
 * change, so text written earlier stays valid when the set grows.
 */
int kk_fontfile_subset(fz_context *ctx, fz_font *font, const int *gids, int count, kk_bytes *out)
{
	fz_buffer *whole = NULL, *subset = NULL;
	unsigned char *data;

	memset(out, 0, sizeof *out);
	fz_var(whole);
	fz_var(subset);
	fz_try(ctx)
	{
		size_t len = fz_buffer_storage(ctx, font->buffer, &data);
		if (len > 4 && !memcmp(data, "ttcf", 4))
			whole = fz_extract_ttf_from_ttc(ctx, font);
		else
			whole = fz_keep_buffer(ctx, font->buffer);
		subset = fz_subset_ttf_for_gids(ctx, whole, (int *)gids, count, 0, 1);
		kk_bytes_from_buffer(ctx, out, subset);
	}
	fz_always(ctx)
	{
		fz_drop_buffer(ctx, whole);
		fz_drop_buffer(ctx, subset);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}
