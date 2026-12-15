"""Checks files with two independent tools: qpdf (structure) and PDFium, the engine of Chrome (rendering).

Usage: .tools\\venv\\Scripts\\python.exe scripts\\check_pdf.py FILE[=EXPECTED TEXT] ... [--png DIR] [--page N]
The text may be on any page unless one is given. `--png` saves a picture of the page (the first one by default).
"""
import argparse
import pathlib
import sys

import pikepdf
import pypdfium2 as pdfium

parser = argparse.ArgumentParser()
parser.add_argument('files', nargs='+')
parser.add_argument('--png', type=pathlib.Path)
parser.add_argument('--page', type=int)
args = parser.parse_args()
sys.stdout.reconfigure(encoding='utf-8')
failed = 0
for item in args.files:
    path, _, expected = item.partition('=')
    problems = []
    with pikepdf.open(path) as pdf:
        problems += [str(p) for p in pdf.check_pdf_syntax()]
    doc = pdfium.PdfDocument(path)
    pages = [args.page - 1] if args.page else range(len(doc))
    texts = (' '.join(doc[i].get_textpage().get_text_bounded().split()) for i in pages)
    if expected and not any(expected in text for text in texts):
        problems.append(f'text {expected!r} not found by PDFium')
    if args.png:
        args.png.mkdir(parents=True, exist_ok=True)
        doc[pages[0]].render(scale=2).to_pil().save(args.png / (pathlib.Path(path).stem + '.png'))
    print(f'{pathlib.Path(path).name}: {len(doc)} pages,', 'OK' if not problems else 'PROBLEMS: ' + '; '.join(problems))
    failed += bool(problems)
sys.exit(failed > 0)
