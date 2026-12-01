type TBox = readonly [left: number, top: number, right: number, bottom: number];

export interface ITesseractHocrWord {
    text: string;
    box: TBox;
    /** Raw attributes Tesseract adds to a word, such as ` dir='rtl'` or ` lang='eng'`. */
    attributes?: string;
}

export interface ITesseractHocrLine {
    box: TBox;
    /** The line's geometry after its box, such as `baseline 0.012 -11` or `textangle 90`. */
    geometry?: string;
    words: readonly ITesseractHocrWord[];
}

export interface ITesseractHocrBlock {
    /** The paragraph's `dir` and `lang`. */
    direction?: 'ltr' | 'rtl';
    lang?: string;
    lines: readonly ITesseractHocrLine[];
}

function escape(text: string) {
    return text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll("'", '&#39;').replaceAll('"', '&quot;');
}

function union(boxes: readonly TBox[]): TBox {
    return boxes.reduce<TBox>(
        (all, box) => [Math.min(all[0], box[0]), Math.min(all[1], box[1]), Math.max(all[2], box[2]), Math.max(all[3], box[3])],
        [Infinity, Infinity, -Infinity, -Infinity],
    );
}

/**
 * One page of Tesseract 5.5.3's hOCR as `hocr_char_boxes=0` writes it, on a
 * `width` x `height` raster: one block and paragraph per entry of `blocks`.
 */
export function tesseractHocr(width: number, height: number, blocks: readonly ITesseractHocrBlock[]) {
    let wordId = 0;
    let lineId = 0;
    const body = blocks
        .map((block, blockIndex) => {
            const lineBoxes = block.lines.map((line) => line.box);
            const box = union(lineBoxes).join(' ');
            const lines = block.lines
                .map((line) => {
                    lineId += 1;
                    const words = line.words
                        .map((word) => {
                            wordId += 1;
                            return `      <span class='ocrx_word' id='word_1_${wordId}' title='bbox ${word.box.join(' ')}; x_wconf 95'${word.attributes ?? ''}>${escape(word.text)}</span>`;
                        })
                        .join('\n');
                    const geometry = line.geometry ? `; ${line.geometry}` : '';
                    return `     <span class='ocr_line' id='line_1_${lineId}' title="bbox ${line.box.join(' ')}${geometry}; x_size 40; x_descenders 8; x_ascenders 10">
${words}
     </span>`;
                })
                .join('\n');
            const dir = block.direction === 'rtl' ? " dir='rtl'" : '';
            const lang = block.lang ? ` lang='${escape(block.lang)}'` : " lang='eng'";
            return `   <div class='ocr_carea' id='block_1_${blockIndex + 1}' title="bbox ${box}">
    <p class='ocr_par'${dir} id='par_1_${blockIndex + 1}'${lang} title="bbox ${box}">
${lines}
    </p>
   </div>`;
        })
        .join('\n');
    return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN"
    "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">
<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en" lang="en">
 <head>
  <title></title>
  <meta http-equiv="Content-Type" content="text/html;charset=utf-8"/>
  <meta name='ocr-system' content='tesseract 5.5.3' />
  <meta name='ocr-capabilities' content='ocr_page ocr_carea ocr_par ocr_line ocrx_word ocrp_dir ocrp_lang ocrp_wconf'/>
 </head>
 <body>
  <div class='ocr_page' id='page_1' title='image "/work/page.ppm"; bbox 0 0 ${width} ${height}; ppageno 0; scan_res 300 300'>
${body}
  </div>
 </body>
</html>
`;
}

/** A one-line page of `words`, each 120 px wide and 130 px after the one before, as a pass returns it. */
export function tesseractHocrLine(width: number, height: number, words: readonly string[]) {
    let left = 20;
    return tesseractHocr(width, height, [
        {
            lines: [
                {
                    box: [20, 30, Math.min(width, 20 + words.length * 130), 60],
                    words: words.map((text) => {
                        const box: TBox = [left, 30, Math.min(width, left + 120), 60];
                        left += 130;
                        return {text, box};
                    }),
                },
            ],
        },
    ]);
}
