"""Generates test files into testdata/generated (not stored in git).

Usage: .tools\\venv\\Scripts\\python.exe scripts\\make_testdata.py [real] [special] [book] [scans] [formats] [drawing] [huge]

"real" holds ordinary documents: a page printed by Edge and the PDF files that installed programs bring along (they
differ from computer to computer). "special" holds small files with unusual properties. The others are large and go
to "heavy". Without arguments everything except "huge" is created; "huge" makes two files of more than 4 GB.
"""
import io
import math
import os
import pathlib
import random
import subprocess
import sys
import tempfile
import time
import zlib

import pikepdf
from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / 'testdata' / 'generated' / 'heavy'
EDGE = pathlib.Path(r'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe')
WORDS = ('документ система страница работа процесс решение данные проект результат метод анализ качество '
         'производство оборудование техника материал изделие параметр значение контроль проверка измерение '
         'расчёт нагрузка прочность температура давление скорость объём масса длина ширина высота чертёж '
         'стандарт требование условие эксплуатация обслуживание ремонт монтаж сборка поставка договор '
         'предприятие отдел специалист инженер руководитель организация управление развитие').split()
LINKS = 'и в на с по для при под над без между через после перед однако поэтому также если когда чтобы'.split()


class Writer:
    """Writes a PDF object by object, so files of any size need little memory."""

    def __init__(self, path, xref_stream=False):
        self.file = open(path, 'wb', buffering=1 << 20)
        self.offsets = {}
        self.xref_stream = xref_stream
        self.file.write(b'%PDF-1.7\n%\xe2\xe3\xcf\xd3\n')

    def obj(self, number, body, stream=None):
        self.offsets[number] = self.file.tell()
        self.file.write(b'%d 0 obj\n' % number)
        if stream is None:
            self.file.write(body)
        else:
            self.file.write(b'<<%s/Length %d>>\nstream\n' % (body, len(stream)))
            self.file.write(stream)
            self.file.write(b'\nendstream')
        self.file.write(b'\nendobj\n')

    def finish(self, root):
        size = max(self.offsets) + 1
        start = self.file.tell()
        if self.xref_stream:
            self.offsets[size] = start
            rows = b''.join(
                (b'\x01' + self.offsets[n].to_bytes(5, 'big') + b'\0\0') if n in self.offsets else b'\0' * 8
                for n in range(size + 1))
            body = b'/Type/XRef/W[1 5 2]/Size %d/Root %d 0 R/Filter/FlateDecode' % (size + 1, root)
            self.obj(size, body, zlib.compress(rows))
        else:
            self.file.write(b'xref\n0 %d\n0000000000 65535 f \n' % size)
            for n in range(1, size):
                self.file.write(b'%010d 00000 n \n' % self.offsets[n] if n in self.offsets else b'0000000000 65535 f \n')
            self.file.write(b'trailer\n<</Size %d/Root %d 0 R>>\n' % (size, root))
        self.file.write(b'startxref\n%d\n%%%%EOF\n' % start)
        self.file.close()


def sentence(rng):
    words = []
    for _ in range(rng.randint(6, 16)):
        words.append(rng.choice(WORDS if rng.random() < 0.72 else LINKS))
    return ' '.join(words).capitalize() + '.'


def print_page(source, target):
    """Prints an HTML file to a PDF with Edge."""
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as profile:
        subprocess.run([EDGE, '--headless', '--disable-gpu', '--no-first-run', f'--user-data-dir={profile}',
                        '--no-pdf-header-footer', f'--print-to-pdf={target}', source.as_uri()],
                       check=True, capture_output=True)
        for _ in range(100):
            if target.exists() and target.stat().st_size:
                break
            time.sleep(0.1)


def make_real():
    out = OUT.parent / 'real'
    out.mkdir(exist_ok=True)
    print_page(ROOT / 'testdata' / 'article.html', out / 'edge-article.pdf')
    for root in (os.environ.get('ProgramFiles'), os.environ.get('ProgramFiles(x86)')):
        for folder, _, files in os.walk(root or ''):
            for file in files:
                source = pathlib.Path(folder, file)
                if source.suffix.lower() == '.pdf' and source.stat().st_size < 50 << 20:
                    name = '_'.join(source.relative_to(root).parts).replace(' ', '_')
                    (out / name).write_bytes(source.read_bytes())


def make_book(pages=10_000):
    """Text pages printed by Edge, repeated with separate contents, page numbers and an outline."""
    rng = random.Random(1)
    html = ['<html lang="ru"><meta charset="utf-8"><style>@page{size:A4;margin:20mm}',
            'body{font:11pt/1.4 "Times New Roman"}p{text-align:justify;text-indent:1em;margin:0 0 6pt}',
            'h2{font:bold 14pt Arial}</style>']
    for chapter in range(40):
        html.append(f'<h2>Раздел {chapter + 1}. {rng.choice(WORDS).capitalize()} и {rng.choice(WORDS)}</h2>')
        for _ in range(9):
            html.append('<p>' + ' '.join(sentence(rng) for _ in range(rng.randint(4, 8))) + '</p>')
    with tempfile.TemporaryDirectory() as tmp:
        source, printed = pathlib.Path(tmp) / 'book.html', pathlib.Path(tmp) / 'book.pdf'
        source.write_text('\n'.join(html), encoding='utf-8')
        print_page(source, printed)
        pdf = pikepdf.open(io.BytesIO(printed.read_bytes()))
    templates = [(p.Contents.read_bytes(), p.Resources, p.MediaBox) for p in pdf.pages]
    del pdf.pages[:]
    helvetica = pdf.make_indirect(pikepdf.Dictionary(
        Type=pikepdf.Name.Font, Subtype=pikepdf.Name.Type1, BaseFont=pikepdf.Name.Helvetica))
    for _, resources, _ in templates:
        resources.Font.KkNumber = helvetica
    for n in range(pages):
        data, resources, box = templates[n % len(templates)]
        number = b'\nq 1 0 0 1 0 0 cm BT /KkNumber 9 Tf 280 30 Td (Page %d of %d) Tj ET Q\n' % (n + 1, pages)
        page = pikepdf.Dictionary(Type=pikepdf.Name.Page, MediaBox=box, Resources=resources,
                                  Contents=pdf.make_stream(b'q\n' + data + b'\nQ' + number))
        pdf.pages.append(pikepdf.Page(pdf.make_indirect(page)))
    with pdf.open_outline() as outline:
        for part in range(0, pages, 500):
            item = pikepdf.OutlineItem(f'Часть {part // 500 + 1}', part)
            for chapter in range(part, min(part + 500, pages), 50):
                item.children.append(pikepdf.OutlineItem(f'Глава {chapter // 50 + 1}. Страницы с {chapter + 1}', chapter))
            outline.root.append(item)
    pdf.save(OUT / 'book-10000.pdf', object_stream_mode=pikepdf.ObjectStreamMode.generate)


def scan_image(rng, number, size=(2480, 3508), gray=False):
    """A page of text photographed with noise, shadows and a coloured stamp."""
    image = Image.new('RGB', size, (238, 232, 218))
    draw = ImageDraw.Draw(image)
    font = ImageFont.truetype(r'C:\Windows\Fonts\times.ttf', 50)
    y = 250
    while y < size[1] - 300:
        line = ''
        while draw.textlength(line, font=font) < size[0] - 620:
            line += rng.choice(WORDS) + ' '
        draw.text((260, y), line, font=font, fill=(40, 38, 45))
        y += 74
    draw.text((1100, 120), f'Скан {number}', font=font, fill=(40, 38, 45))
    draw.ellipse((1500, 2700, 2100, 3300), outline=(60, 70, 170), width=14)
    noise = Image.effect_noise(size, 26).convert('RGB')
    image = Image.blend(image, noise, 0.12).filter(ImageFilter.GaussianBlur(0.7))
    return image.convert('L') if gray else image


def jpeg(image, quality):
    data = io.BytesIO()
    image.save(data, 'JPEG', quality=quality)
    return data.getvalue()


def write_scans(path, images, count, xref_stream=False):
    """Pages that show one JPEG each, with an invisible text layer like recognised scans have."""
    writer = Writer(path, xref_stream)
    writer.obj(1, b'<</Type/Catalog/Pages 2 0 R>>')
    writer.obj(3, b'<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>')
    kids = []
    for n in range(count):
        data, (w, h) = images[n % len(images)]
        page, contents, picture = 4 + n * 3, 5 + n * 3, 6 + n * 3
        kids.append(b'%d 0 R' % page)
        writer.obj(picture, b'/Type/XObject/Subtype/Image/Width %d/Height %d/ColorSpace/DeviceRGB'
                            b'/BitsPerComponent 8/Filter/DCTDecode' % (w, h), data)
        text = b'q 595 0 0 842 0 0 cm /Im0 Do Q\nBT 3 Tr /F1 12 Tf 60 780 Td 18 TL (Scanned page number %d) Tj ' % (n + 1)
        text += b''.join(b"(hidden recognised line %d of the scan) ' " % i for i in range(30)) + b'ET'
        writer.obj(contents, b'', text)
        writer.obj(page, b'<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Contents %d 0 R'
                         b'/Resources<</Font<</F1 3 0 R>>/XObject<</Im0 %d 0 R>>>>>>' % (contents, picture))
    writer.obj(2, b'<</Type/Pages/Count %d/Kids[%s]>>' % (count, b' '.join(kids)))
    writer.finish(1)


def unique_scans(count=24, quality=93):
    rng = random.Random(2)
    images = []
    for n in range(count):
        image = scan_image(rng, n + 1)
        images.append((jpeg(image, quality), image.size))
    return images


def make_scans():
    images = unique_scans()
    average = sum(len(d) for d, _ in images) / len(images)
    write_scans(OUT / 'scans-1gb.pdf', images, math.ceil(1024 ** 3 / average))


def make_huge():
    images = unique_scans()
    average = sum(len(d) for d, _ in images) / len(images)
    count = math.ceil(4.4 * 1024 ** 3 / average)
    write_scans(OUT / 'huge-table.pdf', images, count)
    write_scans(OUT / 'huge-stream.pdf', images, count, xref_stream=True)


def make_formats(pages=12):
    """The same scans as JPEG 2000 and as black and white fax pages."""
    rng = random.Random(3)
    for name in ('jpx', 'fax'):
        writer = Writer(OUT / f'scans-{name}.pdf')
        writer.obj(1, b'<</Type/Catalog/Pages 2 0 R>>')
        kids = []
        for n in range(pages):
            data = io.BytesIO()
            if name == 'jpx':
                image = scan_image(rng, n + 1)
                image.save(data, 'JPEG2000', quality_mode='rates', quality_layers=[18], irreversible=True)
                body, stream = b'/Filter/JPXDecode/ColorSpace/DeviceRGB/BitsPerComponent 8', data.getvalue()
            else:
                image = scan_image(rng, n + 1, gray=True).point(lambda v: 255 if v > 150 else 0).convert('1')
                image.save(data, 'TIFF', compression='group4', strip_size=1 << 30)
                tiff = Image.open(data)
                offsets, counts = tiff.tag_v2[273], tiff.tag_v2[279]
                assert len(offsets) == 1, 'expected a single strip'
                raw = data.getvalue()
                body = (b'/Filter/CCITTFaxDecode/ColorSpace/DeviceGray/BitsPerComponent 1'
                        b'/DecodeParms<</K -1/Columns %d/Rows %d/BlackIs1 %s>>'
                        % (image.width, image.height, b'true' if tiff.tag_v2[262] == 1 else b'false'))
                stream = raw[offsets[0]:offsets[0] + counts[0]]
            page = 3 + n * 3
            kids.append(b'%d 0 R' % page)
            writer.obj(page + 2, b'/Type/XObject/Subtype/Image/Width %d/Height %d%s' % (*image.size, body), stream)
            writer.obj(page + 1, b'', b'q 595 0 0 842 0 0 cm /Im0 Do Q')
            writer.obj(page, b'<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Contents %d 0 R'
                             b'/Resources<</XObject<</Im0 %d 0 R>>>>>>' % (page + 1, page + 2))
        writer.obj(2, b'<</Type/Pages/Count %d/Kids[%s]>>' % (pages, b' '.join(kids)))
        writer.finish(1)


def make_drawing(lines=350_000):
    """An A0 plan with walls, hatching, contour lines and tens of thousands of labels."""
    rng = random.Random(4)
    width, height = 3370, 2384
    out = ['1 J 1 j 0.25 w\n']
    for _ in range(lines // 10):
        x, y = rng.uniform(40, width - 80), rng.uniform(40, height - 80)
        kind = rng.random()
        if kind < 0.5:  # room with hatching
            w, h = rng.uniform(4, 40), rng.uniform(4, 40)
            out.append(f'{rng.choice([0.1, 0.25, 0.5])} w {x:.2f} {y:.2f} {w:.2f} {h:.2f} re S\n')
            for i in range(8):
                out.append(f'{x + w * i / 8:.2f} {y:.2f} m {x + w:.2f} {y + h * (1 - i / 8):.2f} l S\n')
        elif kind < 0.8:  # contour line
            out.append(f'0.1 w {rng.random():.2f} {rng.random() * .5:.2f} 0.2 RG {x:.2f} {y:.2f} m ')
            for _ in range(6):
                points = []
                for _ in range(3):
                    x += rng.uniform(-9, 12)
                    y += rng.uniform(-9, 12)
                    points.append(f'{x:.2f} {y:.2f}')
                out.append(' '.join(points) + ' c ')
            out.append('S 0 G\n')
        elif kind < 0.9:
            out.append(f'q [2 1] 0 d {x:.2f} {y:.2f} m {x + rng.uniform(20, 200):.2f} {y:.2f} l S Q\n')
        else:
            out.append(f'BT /F1 {rng.choice([2, 3, 4])} Tf {x:.2f} {y:.2f} Td (R{rng.randint(100, 9999)} / {rng.randint(1, 99)} mm) Tj ET\n')
    writer = Writer(OUT / 'drawing-a0.pdf')
    writer.obj(1, b'<</Type/Catalog/Pages 2 0 R>>')
    writer.obj(2, b'<</Type/Pages/Count 1/Kids[3 0 R]>>')
    writer.obj(3, b'<</Type/Page/Parent 2 0 R/MediaBox[0 0 %d %d]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>' % (width, height))
    writer.obj(4, b'/Filter/FlateDecode', zlib.compress(''.join(out).encode(), 6))
    writer.obj(5, b'<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>')
    writer.finish(1)


def text_page(pdf, text, extra=''):
    """A new page with one line of text; returns it."""
    page = pdf.add_blank_page(page_size=(595, 842))
    page.Resources = pikepdf.Dictionary(Font=pikepdf.Dictionary(F1=pikepdf.Dictionary(
        Type=pikepdf.Name.Font, Subtype=pikepdf.Name.Type1, BaseFont=pikepdf.Name.Helvetica)))
    page.Contents = pdf.make_stream(f'BT /F1 20 Tf 72 760 Td ({text}) Tj ET {extra}'.encode('cp1252'))
    return page


def make_special():
    """Small files with unusual properties, in testdata/generated/special."""
    out = OUT.parent / 'special'
    out.mkdir(exist_ok=True)

    # A signature field with a value (not a real signature: only its presence matters).
    pdf = pikepdf.new()
    page = text_page(pdf, 'Signed document')
    field = pdf.make_indirect(pikepdf.Dictionary(
        Type=pikepdf.Name.Annot, Subtype=pikepdf.Name.Widget, FT=pikepdf.Name.Sig, T='Signature1', Rect=[72, 600, 272, 660],
        F=132, P=page.obj, V=pdf.make_indirect(pikepdf.Dictionary(
            Type=pikepdf.Name.Sig, Filter=pikepdf.Name('/Adobe.PPKLite'), SubFilter=pikepdf.Name('/adbe.pkcs7.detached'),
            ByteRange=[0, 100, 200, 300], Contents=b'\\0' * 64))))
    page.Annots = pikepdf.Array([field])
    pdf.Root.AcroForm = pdf.make_indirect(pikepdf.Dictionary(Fields=[field], SigFlags=3))
    pdf.save(out / 'signed.pdf')

    # Opens only with the password "123".
    pdf = pikepdf.new()
    for number in range(3):
        text_page(pdf, f'Protected page {number + 1}')
    pdf.save(out / 'password.pdf', encryption=pikepdf.Encryption(user='123', owner='owner', R=6))

    # Two layers, the second one is switched off.
    pdf = pikepdf.new()
    page = text_page(pdf, 'Two layers', '/OC /A BDC 0 0 1 rg 72 500 200 100 re f EMC /OC /B BDC 1 0 0 rg 300 500 200 100 re f EMC')
    layers = [pdf.make_indirect(pikepdf.Dictionary(Type=pikepdf.Name.OCG, Name=name)) for name in ('Shown', 'Hidden')]
    page.Resources.Properties = pikepdf.Dictionary(A=layers[0], B=layers[1])
    pdf.Root.OCProperties = pikepdf.Dictionary(OCGs=layers, D=pikepdf.Dictionary(Order=layers, OFF=[layers[1]]))
    pdf.save(out / 'layers.pdf')
    make_form(out / 'form.pdf')


def make_form(path):
    """Fields of all kinds on two pages, an attached file and a paper clip."""
    Name, Dict, Array = pikepdf.Name, pikepdf.Dictionary, pikepdf.Array
    pdf = pikepdf.new()
    labels = ['Name', 'Notes', 'Code', 'I agree', 'Size:   S          M          L', 'City', 'Days', 'Colour', 'Password']
    heights = [740, 690, 600, 560, 530, 490, 450, 370, 330]
    text = ' '.join(f'1 0 0 1 72 {y} Tm ({label}) Tj' for label, y in zip(labels, heights))
    page = text_page(pdf, 'Application form', f'BT /F1 12 Tf {text} ET')
    page.Contents = pdf.make_stream(page.Contents.read_bytes().replace(b'72 760 Td', b'72 790 Td'))
    second = text_page(pdf, 'Second page')
    for p in (page, second):
        p.Annots = pdf.make_indirect(Array())
    look = Dict(BC=[0.4, 0.5, 0.7], BG=[0.97, 0.98, 1])
    da = b'/Helv 0 Tf 0 0 0.5 rg'

    def box(on, rect, **more):
        widget = pdf.make_indirect(Dict(Type=Name.Annot, Subtype=Name.Widget, Rect=rect, F=4, P=on.obj, MK=look, **more))
        on.Annots.append(widget)
        return widget

    def states(on, shape):
        def look(content):
            return pdf.make_stream(content, Type=Name.XObject, Subtype=Name.Form, BBox=[0, 0, 14, 14])
        frame = b'0.4 0.5 0.7 RG 0.5 0.5 13 13 re S '
        return Dict(N=Dict({'/' + on: look(frame + shape), '/Off': look(frame)}))

    tick = b'0 0 0.5 RG 2 w 3 7 m 6 4 l 11 11 l S'
    fields = []
    person = pdf.make_indirect(Dict(FT=Name.Tx, T='person', TU='Name and surname', DA=da, Kids=Array()))
    for on, rect in ((page, [170, 735, 420, 753]), (second, [72, 700, 322, 718])):
        person.Kids.append(box(on, rect, Parent=person))
    fields.append(person)
    fields.append(box(page, [170, 630, 420, 720], FT=Name.Tx, T='notes', Ff=1 << 12, DA=b'/Helv 11 Tf 0 g'))
    fields.append(box(page, [170, 595, 320, 613], FT=Name.Tx, T='code', Ff=1 << 24, MaxLen=8, DA=da))
    fields.append(box(page, [170, 556, 184, 570], FT=Name.Btn, T='agree', AS=Name.Off, AP=states('Yes', tick)))
    size = pdf.make_indirect(Dict(FT=Name.Btn, T='size', Ff=(1 << 15) | (1 << 14), Kids=Array()))
    for number, state in enumerate('SML'):
        x = 130 + 45 * number
        size.Kids.append(box(page, [x, 527, x + 14, 541], Parent=size, AS=Name.Off, AP=states(state, tick)))
    fields.append(size)
    cities = [['msk', 'Москва'], ['spb', 'Санкт-Петербург'], ['kzn', 'Казань']]
    fields.append(box(page, [170, 485, 320, 503], FT=Name.Ch, T='city', Ff=1 << 17, Opt=cities, DA=da))
    days = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday']
    fields.append(box(page, [170, 400, 320, 462], FT=Name.Ch, T='days', Ff=1 << 21, Opt=days, DA=b'/Helv 11 Tf 0 g'))
    fields.append(box(page, [170, 365, 320, 383], FT=Name.Ch, T='colour', Ff=3 << 17, Opt=['red', 'green'], DA=da))
    fields.append(box(page, [170, 325, 320, 343], FT=Name.Tx, T='password', Ff=1 << 13, DA=da))
    helvetica = Dict(Type=Name.Font, Subtype=Name.Type1, BaseFont=Name.Helvetica, Encoding=Name.WinAnsiEncoding)
    pdf.Root.AcroForm = pdf.make_indirect(Dict(Fields=fields, DA=b'/Helv 0 Tf 0 g', DR=Dict(Font=Dict(Helv=helvetica))))
    pdf.attachments['readme.txt'] = b'An attached file.'
    spec = pikepdf.AttachedFileSpec(pdf, b'A file on a page.', filename='clip.txt')
    page.Annots.append(pdf.make_indirect(Dict(Type=Name.Annot, Subtype=Name.FileAttachment, Rect=[500, 780, 514, 800],
                                              F=4, FS=spec.obj, Name=Name.Paperclip)))
    pdf.save(path)


MAKERS = {'real': make_real, 'special': make_special, 'book': make_book, 'scans': make_scans, 'formats': make_formats,
          'drawing': make_drawing, 'huge': make_huge}

if __name__ == '__main__':
    OUT.mkdir(parents=True, exist_ok=True)
    for name in sys.argv[1:] or [n for n in MAKERS if n != 'huge']:
        started = time.time()
        MAKERS[name]()
        print(f'{name}: {time.time() - started:.0f} s')
    for file in sorted(OUT.glob('*.pdf')):
        print(f'{file.name:22} {file.stat().st_size / 1024 ** 2:9.1f} MB')
