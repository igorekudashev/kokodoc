"""Checks files with two independent tools: qpdf (structure) and PDFium, the engine of Chrome (rendering).

Usage: .tools\\venv\\Scripts\\python.exe scripts\\check_pdf.py FILE[=EXPECTED TEXT] ... [--png DIR] [--page N]
"""
import argparse
import pathlib
import sys

import pikepdf
import pypdfium2 as pdfium

parser = argparse.ArgumentParser()
parser.add_argument('files', nargs='+')
parser.add_argument('--png', type=pathlib.Path)
parser.add_argument('--page', type=int, default=1)
args = parser.parse_args()
failed = 0
for item in args.files:
    path, _, expected = item.partition('=')
    problems = []
    with pikepdf.open(path) as pdf:
        problems += [str(p) for p in pdf.check_pdf_syntax()]
    doc = pdfium.PdfDocument(path)
    page = doc[args.page - 1]
    text = page.get_textpage().get_text_bounded()
    if expected and expected not in ' '.join(text.split()):
        problems.append(f'text {expected!r} not found by PDFium')
    if args.png:
        args.png.mkdir(parents=True, exist_ok=True)
        page.render(scale=2).to_pil().save(args.png / (pathlib.Path(path).stem + '.png'))
    print(f'{pathlib.Path(path).name}: {len(doc)} pages,', 'OK' if not problems else 'PROBLEMS: ' + '; '.join(problems))
    failed += bool(problems)
sys.exit(failed > 0)
