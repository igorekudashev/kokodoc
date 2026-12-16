/* Record native vector drawings directly in Fitz. No PDF objects or temporary files. */
#include "kk.h"

int kk_drawing_new(fz_context *ctx, fz_display_list **list, fz_device **dev)
{
	KK_RUN(ctx, {
		*list = fz_new_display_list(ctx, fz_infinite_rect);
		*dev = fz_new_list_device(ctx, *list);
	});
}

static float rgb(uint32_t argb, float *color)
{
	color[0] = ((argb >> 16) & 255) / 255.0f;
	color[1] = ((argb >> 8) & 255) / 255.0f;
	color[2] = (argb & 255) / 255.0f;
	return (argb >> 24) / 255.0f;
}

int kk_drawing_path(fz_context *ctx, fz_device *dev, const fz_point *points, size_t len,
	uint32_t fill, uint32_t line, float width, int dashed)
{
	fz_path *path = NULL;
	fz_stroke_state *stroke = NULL;
	float color[3], alpha;
	size_t i;
	if (len < 2) return KK_OK;
	fz_var(path);
	fz_var(stroke);
	fz_try(ctx)
	{
		path = fz_new_path(ctx);
		fz_moveto(ctx, path, points[0].x, points[0].y);
		for (i = 1; i < len; ++i)
			fz_lineto(ctx, path, points[i].x, points[i].y);
		if (points[0].x == points[len-1].x && points[0].y == points[len-1].y)
			fz_closepath(ctx, path);
		if ((alpha = rgb(fill, color)) > 0)
			fz_fill_path(ctx, dev, path, 0, fz_identity, fz_device_rgb(ctx), color, alpha, fz_default_color_params);
		if ((alpha = rgb(line, color)) > 0)
		{
			stroke = fz_new_stroke_state(ctx);
			stroke->linewidth = width;
			stroke->linejoin = FZ_LINEJOIN_ROUND;
			if (dashed)
			{
				stroke->dash_len = 2;
				stroke->dash_list[0] = width * 5 + 2;
				stroke->dash_list[1] = width * 3 + 1;
			}
			fz_stroke_path(ctx, dev, path, stroke, fz_identity, fz_device_rgb(ctx), color, alpha, fz_default_color_params);
		}
	}
	fz_always(ctx)
	{
		fz_drop_path(ctx, path);
		fz_drop_stroke_state(ctx, stroke);
	}
	fz_catch(ctx) return kk_fail(ctx);
	return KK_OK;
}

typedef struct { float x, y; uint32_t gid, unicode; } kk_positioned;

int kk_drawing_text(fz_context *ctx, fz_device *dev, fz_font *font, const fz_matrix *matrix,
	uint32_t argb, const kk_positioned *glyphs, size_t len)
{
	fz_text *text = NULL;
	fz_matrix m = *matrix;
	float color[3], alpha = rgb(argb, color);
	size_t i;
	fz_var(text);
	fz_try(ctx)
	{
		text = fz_new_text(ctx);
		for (i = 0; i < len; ++i)
		{
			m.e = glyphs[i].x;
			m.f = glyphs[i].y;
			fz_show_glyph(ctx, text, font, m, glyphs[i].gid, glyphs[i].unicode, 0, 0, FZ_BIDI_NEUTRAL, FZ_LANG_UNSET);
		}
		fz_fill_text(ctx, dev, text, fz_identity, fz_device_rgb(ctx), color, alpha, fz_default_color_params);
	}
	fz_always(ctx) fz_drop_text(ctx, text);
	fz_catch(ctx) return kk_fail(ctx);
	return KK_OK;
}

int kk_drawing_image(fz_context *ctx, fz_device *dev, const fz_matrix *matrix,
	const unsigned char *data, size_t len, uint32_t *size)
{
	fz_buffer *buffer = NULL;
	fz_image *image = NULL;
	fz_var(buffer);
	fz_var(image);
	fz_try(ctx)
	{
		buffer = fz_new_buffer_from_copied_data(ctx, data, len);
		image = fz_new_image_from_buffer(ctx, buffer);
		size[0] = image->w;
		size[1] = image->h;
		fz_fill_image(ctx, dev, image, *matrix, 1, fz_default_color_params);
	}
	fz_always(ctx)
	{
		fz_drop_image(ctx, image);
		fz_drop_buffer(ctx, buffer);
	}
	fz_catch(ctx) return kk_fail(ctx);
	return KK_OK;
}

int kk_drawing_close(fz_context *ctx, fz_device *dev)
{
	KK_RUN(ctx, fz_close_device(ctx, dev));
}

void kk_drawing_drop(fz_context *ctx, fz_device *dev)
{
	fz_drop_device(ctx, dev);
}
