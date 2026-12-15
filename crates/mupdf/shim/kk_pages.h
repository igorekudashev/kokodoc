/* Helpers shared by kk_pages.c and kk_graft.c. All of them throw MuPDF exceptions. */
#ifndef KK_PAGES_H
#define KK_PAGES_H

#include "kk.h"

#define KK_MAX_DEPTH 64

/* Node of the page tree and position among its children at which page number `at` is, or would be. */
void kk_find_place(fz_context *ctx, pdf_document *doc, int at, pdf_obj **parent, int *position);

/* Adds pages to a node. The pages themselves must already name it as their parent. */
void kk_add_kids(fz_context *ctx, pdf_document *doc, pdf_obj *parent, int position, pdf_obj **pages, int n);

/* Gives a page its own values where it would otherwise take over those of its new parent. */
void kk_shield_page(fz_context *ctx, pdf_obj *page, pdf_obj *parent);

/* Adjusts page labels after pages were removed (`marked`) or after `inserted` pages came in front of `at`. */
void kk_move_labels(fz_context *ctx, pdf_document *doc, const uint8_t *marked, int count, int at, int inserted);

/* Destination array of a bookmark or link, or NULL. */
pdf_obj *kk_item_dest(fz_context *ctx, pdf_document *doc, pdf_obj *item);

/* Length of the file a document was opened from, without data that continues it; 0 if there is none. */
int64_t kk_own_length(pdf_document *doc);

#endif
