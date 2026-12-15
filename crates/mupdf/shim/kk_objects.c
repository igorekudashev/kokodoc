/*
 * Generic access to PDF objects and streams.
 *
 * Every function that hands a pdf_obj to Rust returns an owned reference (release with kk_obj_drop).
 * Functions taking a pdf_obj never steal the reference. Indirect references are resolved by MuPDF.
 */

#include "kk.h"

#include <stdlib.h>
#include <string.h>

void kk_obj_drop(fz_context *ctx, pdf_obj *obj)
{
	pdf_drop_obj(ctx, obj);
}

pdf_obj *kk_obj_keep(fz_context *ctx, pdf_obj *obj)
{
	return pdf_keep_obj(ctx, obj);
}

/* ---- entry points ---- */

int kk_trailer(fz_context *ctx, pdf_document *doc, pdf_obj **out)
{
	KK_RUN(ctx, *out = pdf_keep_obj(ctx, pdf_trailer(ctx, doc)));
}

int kk_page_object(fz_context *ctx, pdf_document *doc, int index, pdf_obj **out)
{
	KK_RUN(ctx, *out = pdf_keep_obj(ctx, pdf_lookup_page_obj(ctx, doc, index)));
}

int kk_object_by_number(fz_context *ctx, pdf_document *doc, int num, pdf_obj **out)
{
	KK_RUN(ctx, *out = pdf_new_indirect(ctx, doc, num, 0));
}

/* ---- reading ---- */

enum { KIND_NULL, KIND_BOOL, KIND_INT, KIND_REAL, KIND_STRING, KIND_NAME, KIND_ARRAY, KIND_DICT };

int kk_obj_kind(fz_context *ctx, pdf_obj *obj)
{
	int kind = KIND_NULL;
	fz_try(ctx)
	{
		if (pdf_is_dict(ctx, obj)) kind = KIND_DICT;
		else if (pdf_is_array(ctx, obj)) kind = KIND_ARRAY;
		else if (pdf_is_name(ctx, obj)) kind = KIND_NAME;
		else if (pdf_is_int(ctx, obj)) kind = KIND_INT;
		else if (pdf_is_real(ctx, obj)) kind = KIND_REAL;
		else if (pdf_is_string(ctx, obj)) kind = KIND_STRING;
		else if (pdf_is_bool(ctx, obj)) kind = KIND_BOOL;
	}
	fz_catch(ctx)
		kk_fail(ctx);
	return kind;
}

/* Object number of an indirect reference, 0 for a direct object. */
int kk_obj_num(fz_context *ctx, pdf_obj *obj)
{
	return pdf_is_indirect(ctx, obj) ? pdf_to_num(ctx, obj) : 0;
}

int kk_obj_is_stream(fz_context *ctx, pdf_obj *obj)
{
	int result = 0;
	fz_try(ctx)
		result = pdf_is_stream(ctx, obj);
	fz_catch(ctx)
		kk_fail(ctx);
	return result;
}

int kk_obj_int(fz_context *ctx, pdf_obj *obj, int64_t *out)
{
	KK_RUN(ctx, *out = pdf_to_int64(ctx, obj));
}

int kk_obj_real(fz_context *ctx, pdf_obj *obj, float *out)
{
	KK_RUN(ctx, *out = pdf_to_real(ctx, obj));
}

int kk_obj_bool(fz_context *ctx, pdf_obj *obj, int *out)
{
	KK_RUN(ctx, *out = pdf_to_bool(ctx, obj));
}

/* The returned pointer stays valid while the object is alive. */
int kk_obj_name(fz_context *ctx, pdf_obj *obj, const char **out)
{
	KK_RUN(ctx, *out = pdf_to_name(ctx, obj));
}

int kk_obj_string(fz_context *ctx, pdf_obj *obj, const char **out, size_t *len)
{
	KK_RUN(ctx, *out = pdf_to_string(ctx, obj, len));
}

/* A string as UTF-8, whatever encoding it has in the file; borrowed from the object. */
int kk_obj_text(fz_context *ctx, pdf_obj *obj, const char **out)
{
	KK_RUN(ctx, *out = pdf_to_text_string(ctx, obj));
}

int kk_array_len(fz_context *ctx, pdf_obj *obj, int *out)
{
	KK_RUN(ctx, *out = pdf_array_len(ctx, obj));
}

/* Missing entries give NULL. */
int kk_array_get(fz_context *ctx, pdf_obj *obj, int index, pdf_obj **out)
{
	KK_RUN(ctx, *out = pdf_keep_obj(ctx, pdf_array_get(ctx, obj, index)));
}

int kk_dict_len(fz_context *ctx, pdf_obj *obj, int *out)
{
	KK_RUN(ctx, *out = pdf_dict_len(ctx, obj));
}

int kk_dict_entry(fz_context *ctx, pdf_obj *obj, int index, const char **key, pdf_obj **value)
{
	fz_try(ctx)
	{
		*key = pdf_to_name(ctx, pdf_dict_get_key(ctx, obj, index));
		*value = pdf_keep_obj(ctx, pdf_dict_get_val(ctx, obj, index));
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

int kk_dict_get(fz_context *ctx, pdf_obj *obj, const char *key, int inheritable, pdf_obj **out)
{
	KK_RUN(ctx, *out = pdf_keep_obj(ctx, inheritable
		? pdf_dict_gets_inheritable(ctx, obj, key) : pdf_dict_gets(ctx, obj, key)));
}

/* Textual form of an object: used by tests and to compare objects. */
int kk_obj_print(fz_context *ctx, pdf_obj *obj, kk_bytes *out)
{
	fz_buffer *buf = NULL;
	fz_output *o = NULL;
	memset(out, 0, sizeof *out);
	fz_var(buf);
	fz_var(o);
	fz_try(ctx)
	{
		buf = fz_new_buffer(ctx, 256);
		o = fz_new_output_with_buffer(ctx, buf);
		pdf_print_obj(ctx, o, obj, 1, 1);
		fz_close_output(ctx, o);
		kk_bytes_from_buffer(ctx, out, buf);
	}
	fz_always(ctx)
	{
		fz_drop_output(ctx, o);
		fz_drop_buffer(ctx, buf);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- creating ---- */

int kk_new_bool(fz_context *ctx, int v, pdf_obj **out) { *out = v ? PDF_TRUE : PDF_FALSE; return KK_OK; }
int kk_new_int(fz_context *ctx, int64_t v, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_int(ctx, v)); }
int kk_new_real(fz_context *ctx, float v, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_real(ctx, v)); }
int kk_new_name(fz_context *ctx, const char *v, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_name(ctx, v)); }
int kk_new_string(fz_context *ctx, const char *v, size_t len, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_string(ctx, v, len)); }
int kk_new_text_string(fz_context *ctx, const char *v, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_text_string(ctx, v)); }
int kk_new_array(fz_context *ctx, pdf_document *doc, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_array(ctx, doc, 8)); }
int kk_new_dict(fz_context *ctx, pdf_document *doc, pdf_obj **out) { KK_RUN(ctx, *out = pdf_new_dict(ctx, doc, 8)); }

/*
 * Copies an array or dictionary with everything inside it up to references. Nothing may be shared: MuPDF
 * records every change under the number of the object that a part was put into last.
 */
int kk_copy(fz_context *ctx, pdf_obj *v, pdf_obj **out)
{
	fz_try(ctx)
	{
		*out = pdf_deep_copy_obj(ctx, pdf_resolve_indirect(ctx, v));
		pdf_set_obj_parent(ctx, *out, 0);
	}
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* ---- changing ---- */

int kk_array_push(fz_context *ctx, pdf_obj *array, pdf_obj *v) { KK_RUN(ctx, pdf_array_push(ctx, array, v)); }
int kk_array_put(fz_context *ctx, pdf_obj *array, int i, pdf_obj *v) { KK_RUN(ctx, pdf_array_put(ctx, array, i, v)); }
int kk_array_insert(fz_context *ctx, pdf_obj *array, int i, pdf_obj *v) { KK_RUN(ctx, pdf_array_insert(ctx, array, v, i)); }
int kk_array_delete(fz_context *ctx, pdf_obj *array, int i) { KK_RUN(ctx, pdf_array_delete(ctx, array, i)); }
int kk_dict_put(fz_context *ctx, pdf_obj *dict, const char *key, pdf_obj *v) { KK_RUN(ctx, pdf_dict_puts(ctx, dict, key, v)); }
int kk_dict_del(fz_context *ctx, pdf_obj *dict, const char *key) { KK_RUN(ctx, pdf_dict_dels(ctx, dict, key)); }

/* Gives the object a number; returns an indirect reference to it. */
int kk_add_object(fz_context *ctx, pdf_document *doc, pdf_obj *obj, pdf_obj **out)
{
	KK_RUN(ctx, *out = pdf_add_object(ctx, doc, obj));
}

/* ---- streams ---- */

/* raw = 0: decoded contents; raw = 1: contents as stored in the file (decrypted, still compressed). */
int kk_load_stream(fz_context *ctx, pdf_obj *obj, int raw, kk_bytes *out)
{
	fz_buffer *buf = NULL;
	memset(out, 0, sizeof *out);
	fz_var(buf);
	fz_try(ctx)
	{
		buf = raw ? pdf_load_raw_stream(ctx, obj) : pdf_load_stream(ctx, obj);
		kk_bytes_from_buffer(ctx, out, buf);
	}
	fz_always(ctx)
		fz_drop_buffer(ctx, buf);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

/* Adds a new stream object. `dict` may be NULL. With compressed = 1 `data` must match its /Filter. */
int kk_add_stream(fz_context *ctx, pdf_document *doc, const uint8_t *data, size_t len, pdf_obj *dict, int compressed, pdf_obj **out)
{
	fz_buffer *buf = NULL;
	fz_var(buf);
	fz_try(ctx)
	{
		buf = fz_new_buffer_from_copied_data(ctx, data, len);
		*out = pdf_add_stream(ctx, doc, buf, dict, compressed);
	}
	fz_always(ctx)
		fz_drop_buffer(ctx, buf);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}

int kk_update_stream(fz_context *ctx, pdf_document *doc, pdf_obj *obj, const uint8_t *data, size_t len, int compressed)
{
	fz_buffer *buf = NULL;
	fz_var(buf);
	fz_try(ctx)
	{
		buf = fz_new_buffer_from_copied_data(ctx, data, len);
		pdf_update_stream(ctx, doc, obj, buf, compressed);
	}
	fz_always(ctx)
		fz_drop_buffer(ctx, buf);
	fz_catch(ctx)
		return kk_fail(ctx);
	return KK_OK;
}
