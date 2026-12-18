package com.evbviewer.app.engine

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Typeface
import android.net.Uri
import android.util.Base64
import android.webkit.WebResourceRequest
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.util.Locale
import java.util.zip.DeflaterOutputStream
import kotlin.math.cos
import kotlin.math.sin
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue

internal object EngineTestFixtures {
    const val PNG_BASE64 =
        "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAeklEQVR4nO3PUQkAIBTAwBfHeEY0miH8OITBAtxm7fN1wwUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWPHYBFcuBPOU8sicAAAAASUVORK5CYII="
    const val PNG_DESKTOP_SHA256 =
        "4ae4a53f5c6451f5e5f593806646c9e2e7368ca2da8f879962864f1e1f1ec771"

    // tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu (1,144 B, CC0-1.0,
    // SHA-256 55f384a1167c05a9a805077fd3991e5f1b3d4e4a675b050fc729718322cffb53):
    // 2 pages with mixed physical DPI (640x480 @ 72 DPI, 512x512 @ 300 DPI) and source text.
    private const val DJVU_SEARCHABLE_MIXED_DPI_BASE64 =
        "QVQmVEZPUk0AAARsREpWTURJUk0AAAAsgQACAAAARAAAA7T//9u/iiL12ZOxeqGNWPAHZXJxdbuvFnaxX5wqAMNV8H9GT1JN" +
            "AAADaERKVlVJTkZPAAAACgKAAeAYAEgAFgFCRzQ0AAADEQBaAQICgAHgiv//XCYJ/tfahHa+axZOwAXKSDKnZ9pWBrkgKwov" +
            "XU77BRbFJBDJMm0C3BGbeHTb06lnPJyOb1ML4xagIs+yjjhhzoXrUWUJwYuTMow3o9BXeTGC/WLshesH5i4CNeHoAHQ1gJIb" +
            "YfW3xiYFvXadY9gcXNTXHm+QoLphafEfGevZ2CnTNy0FYh1nFgfh+keTshyY2lGs90kXM3ISFfBrY6m4SzF/EN/so7XKGNHw" +
            "GZsuOjn1LeEJeaEPPpxEEMWNDQbXBS4jjsYUcjEdXMExQLgMZP2PQBQiO7C6/QguaEbNSnBCW2jUtAKx0p/////tRuUr23jM" +
            "0QTSDbWqC9OBcSkU6qNJEAVV09Tn8kmhXmV/ZauV+5YpNcQDGmyGQZ/EulnJzTjn1wA4hCX///////////////////////+o" +
            "OJ7afGMCOzIMrtsNFqYEYDfxs88McOk9Hf7gLCRswDzaKAc8yni85S+VllXjRv/MdfaCcP///////tjIywSonHzLOt/n+Mt7" +
            "tDPjfuKFKSt7pNwsIZS3TWELhLW/eqGZqWuQOAAAArZJ1EnmMLT/xg1////////B9Va/GfSmpJ++s0n///////TidpjwROJR" +
            "g1oiPp2mGinsGJzh6Bl7MrICRUa2odnhSPBXImNoMys/4sVCN33hsf/W+uts1tzrwucJUrnvu/6LwqG60KUr0V2/c3IRdirG" +
            "6gCf/I+iQfutL7AX4TqAPdUa65XVqgD5vk4ql0Kh4B+GF85ESV7AeNkHsyNLvmpP8HHxSiCQL23bBXPJITm/bcYF/v21S1iM" +
            "2BbyA4c7aNOxwqa7XLmDr6OYHdYg73E/RFNTG17dROicFzziW3S8UCp4GTvppFzppWCdcrmfbSL2yg6ZnFfsV5yQ14djkEk9" +
            "iv2d0bI2BlgwEILbp2wwVP+VRP9QNoZamd3+cd5Qj2YNVQS5La8EvHcKDpgI89na5kRMjwhFOouT/I/oEGs2EuYk9/jbAMsT" +
            "lKxcvlzPWO/IMZ4NojZ9afd4Whcq7oY+RYBfAFRYVHoAAAAw//++iOohWFbXQl1vyfr7zJk3q6OpY4Sz5Zp9xPtdGkO46ZUv" +
            "mDUHPEArxWFZVlrJRk9STQAAALxESlZVSU5GTwAAAAoCAAIAGAAsARYBU2piegAAAJ6AP+/pXkhOoVTl5AtB0OGLZ5qT10Fa" +
            "UENk05O/tdrkkmjpiGZaXGHT8lg48oMqxQG408YAKLUXVuqtpXN4MY3Esq9cJqlmk3dKvYziSLZtMDOSU5Lj+wOamt7N9ljX" +
            "SeCDf7tgnwdjedrSr4fLZAY8/BuVU4UkuftgjPZXotCv/////+eNIN/Uyvi27NzuLZXJlpWWu0hCKEQWqnnyfw=="

    private data class RasterPage(
        val widthPts: Int,
        val heightPts: Int,
        val widthPx: Int,
        val heightPx: Int,
        val grayscale: Boolean,
        val pixels: ByteArray,
    )

    fun pngBytes(): ByteArray = Base64.decode(PNG_BASE64, Base64.DEFAULT)

    fun djvuSearchableMixedDpiBytes(): ByteArray =
        Base64.decode(DJVU_SEARCHABLE_MIXED_DPI_BASE64, Base64.DEFAULT)

    /**
     * Generates a 2-page PDF with lossless 180-DPI high-entropy RGB image streams
     * so lossy optimization (smallScanned: 150 DPI grayscale JPEG q58) shrinks it sharply.
     */
    fun generateOptimizablePdf(pageCount: Int = 2): ByteArray {
        val widthPx = 480
        val heightPx = 640
        val pages = List(pageCount) { pageIndex ->
            val rgb = ByteArray(widthPx * heightPx * 3)
            var out = 0
            val phase = pageIndex * 0.7
            for (y in 0 until heightPx) {
                val vy = cos(y * 0.045 + phase)
                for (x in 0 until widthPx) {
                    val vx = sin(x * 0.037 + phase)
                    val texture = ((x * 29 + y * 17 + pageIndex * 53) and 0x1f) - 16
                    val r = (128.0 + 70.0 * vx + 35.0 * vy + texture).toInt().coerceIn(0, 255)
                    val g = (128.0 + 55.0 * vy - 45.0 * vx + ((texture * 3) shr 1)).toInt().coerceIn(0, 255)
                    val b = (128.0 + 60.0 * sin((x + y) * 0.025 + phase) - texture).toInt().coerceIn(0, 255)
                    rgb[out++] = r.toByte()
                    rgb[out++] = g.toByte()
                    rgb[out++] = b.toByte()
                }
            }
            RasterPage(
                widthPts = 192,
                heightPts = 256,
                widthPx = widthPx,
                heightPx = heightPx,
                grayscale = false,
                pixels = rgb,
            )
        }
        return buildImagePdf(pages)
    }

    /**
     * Generates a 2-page rasterized book-page PDF (no native PDF text layer) at 144 DPI
     * with clean margins and printed prose lines for scan cleanup detection and conversion.
     */
    fun generateScannedBookPdf(pageCount: Int = 2): ByteArray {
        val pages = List(pageCount) { index ->
            val lines = listOf(
                "Chapter ${index + 1}: Background Processing",
                "The native engine reads page snapshots.",
                "Detection inspects margins and polarity.",
                "Conversion writes cleaned output pages.",
                "Progress updates cross process bounds.",
                "Work continues after switching apps.",
                "Results stay retained until acknowledged.",
                "Acknowledgment removes scratch outputs.",
                "Pages keep clear margins and contrast.",
                "No embedded PDF text is present here.",
                "Raster lines simulate a clean book page.",
                "Second paragraph verifies text layout.",
                "Margins frame the printed content block.",
                "End of generated page ${index + 1}.",
            )
            renderTextRasterPage(
                widthPts = 432,
                heightPts = 576,
                widthPx = 864,
                heightPx = 1152,
                textSizePx = 28f,
                marginLeftPx = 84f,
                marginTopPx = 132f,
                lineStepPx = 56f,
                lines = lines,
            )
        }
        return buildImagePdf(pages)
    }

    /**
     * Generates a crisp 200-DPI single-page raster PDF of English sentences with zero
     * native PDF text operators so OCR preflight selects page 1 and real recognition writes text.
     */
    fun generateOcrPdf(): ByteArray {
        val page = renderTextRasterPage(
            widthPts = 432,
            heightPts = 576,
            widthPx = 1200,
            heightPx = 1600,
            textSizePx = 42f,
            marginLeftPx = 96f,
            marginTopPx = 192f,
            lineStepPx = 88f,
            lines = listOf(
                "Document processing runs in background.",
                "The quick brown fox jumps over dogs.",
                "Clean margins support text recognition.",
                "Each page gets a searchable text layer.",
                "Returning keeps the completed output.",
                "Standard English prose tests native OCR.",
            ),
        )
        return buildImagePdf(listOf(page))
    }

    private fun renderTextRasterPage(
        widthPts: Int,
        heightPts: Int,
        widthPx: Int,
        heightPx: Int,
        textSizePx: Float,
        marginLeftPx: Float,
        marginTopPx: Float,
        lineStepPx: Float,
        lines: List<String>,
    ): RasterPage {
        val bitmap = Bitmap.createBitmap(widthPx, heightPx, Bitmap.Config.ARGB_8888)
        try {
            val canvas = Canvas(bitmap)
            canvas.drawColor(Color.WHITE)
            val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                color = Color.BLACK
                typeface = Typeface.SERIF
                textSize = textSizePx
            }
            lines.forEachIndexed { index, line ->
                canvas.drawText(line, marginLeftPx, marginTopPx + index * lineStepPx, paint)
            }
            val argb = IntArray(widthPx * heightPx)
            bitmap.getPixels(argb, 0, widthPx, 0, 0, widthPx, heightPx)
            val gray = ByteArray(argb.size)
            for (i in argb.indices) {
                val pixel = argb[i]
                val r = (pixel shr 16) and 0xff
                val g = (pixel shr 8) and 0xff
                val b = pixel and 0xff
                gray[i] = ((299 * r + 587 * g + 114 * b + 500) / 1000).toByte()
            }
            return RasterPage(
                widthPts = widthPts,
                heightPts = heightPts,
                widthPx = widthPx,
                heightPx = heightPx,
                grayscale = true,
                pixels = gray,
            )
        } finally {
            bitmap.recycle()
        }
    }

    private fun deflate(data: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        DeflaterOutputStream(out).use { it.write(data) }
        return out.toByteArray()
    }

    private fun buildImagePdf(pages: List<RasterPage>): ByteArray {
        val out = ByteArrayOutputStream()
        fun writeAscii(text: String) = out.write(text.toByteArray(Charsets.US_ASCII))
        writeAscii("%PDF-1.4\n")
        out.write(byteArrayOf('%'.code.toByte(), 0xE2.toByte(), 0xE3.toByte(), 0xCF.toByte(), 0xD3.toByte(), '\n'.code.toByte()))

        val offsets = mutableListOf(0)
        fun beginObj(id: Int) {
            assertEquals(id, offsets.size)
            offsets.add(out.size())
            writeAscii("$id 0 obj\n")
        }

        beginObj(1)
        writeAscii("<< /Type /Catalog /Pages 2 0 R >>\nendobj\n")

        val kids = (pages.indices).joinToString(" ") { "${3 + it * 3} 0 R" }
        beginObj(2)
        writeAscii("<< /Type /Pages /Kids [$kids] /Count ${pages.size} >>\nendobj\n")

        pages.forEachIndexed { index, page ->
            val pageId = 3 + index * 3
            val imageId = pageId + 1
            val contentId = pageId + 2
            val compressed = deflate(page.pixels)
            val colorSpace = if (page.grayscale) "/DeviceGray" else "/DeviceRGB"
            val content = "q ${page.widthPts} 0 0 ${page.heightPts} 0 0 cm /Im0 Do Q"
                .toByteArray(Charsets.US_ASCII)

            beginObj(pageId)
            writeAscii(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${page.widthPts} ${page.heightPts}] " +
                    "/Resources << /XObject << /Im0 $imageId 0 R >> >> /Contents $contentId 0 R >>\nendobj\n",
            )

            beginObj(imageId)
            writeAscii(
                "<< /Type /XObject /Subtype /Image /Width ${page.widthPx} /Height ${page.heightPx} " +
                    "/ColorSpace $colorSpace /BitsPerComponent 8 /Filter /FlateDecode /Length ${compressed.size} >>\nstream\n",
            )
            out.write(compressed)
            writeAscii("\nendstream\nendobj\n")

            beginObj(contentId)
            writeAscii("<< /Length ${content.size} >>\nstream\n")
            out.write(content)
            writeAscii("\nendstream\nendobj\n")
        }

        val xrefOffset = out.size()
        writeAscii("xref\n0 ${offsets.size}\n")
        writeAscii("0000000000 65535 f \n")
        for (i in 1 until offsets.size) {
            writeAscii(String.format(Locale.ROOT, "%010d 00000 n \n", offsets[i]))
        }
        writeAscii("trailer\n<< /Size ${offsets.size} /Root 1 0 R >>\nstartxref\n$xrefOffset\n%%EOF\n")
        return out.toByteArray()
    }

    /**
     * Parses the binary scan-detect record file: (pageCount + 1) little-endian u64 offsets
     * followed by UTF-8 JSON records, one per page.
     */
    fun parseScanDetectRecords(file: File, expectedPages: Int): List<JSONObject> {
        val bytes = file.readBytes()
        val headerBytes = (expectedPages + 1) * 8
        assertTrue("Expected at least $headerBytes bytes, got ${bytes.size}", bytes.size > headerBytes)
        val buffer = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        val offsets = LongArray(expectedPages + 1) { buffer.long }
        assertEquals(headerBytes.toLong(), offsets[0])
        assertEquals(bytes.size.toLong(), offsets[expectedPages])
        return List(expectedPages) { index ->
            val start = offsets[index].toInt()
            val end = offsets[index + 1].toInt()
            assertTrue("Invalid record span [$start, $end)", end > start && end <= bytes.size)
            JSONObject(String(bytes, start, end - start, Charsets.UTF_8))
        }
    }

    /**
     * Resolves a verified OCR model from app private filesDir/ocr-models or installs it
     * via ModelStore from the documented external staging location if staged on the device.
     */
    fun resolveOrInstallOcrModel(app: Context, code: String): File? {
        val store = app.models()
        runCatching { return store.verified(code) }
        val staged = app.getExternalFilesDir(null)?.resolve("ocr-models/$code.traineddata")
            ?.takeIf { it.isFile && it.length() > 0 }
            ?: return null
        staged.inputStream().use { store.install(code, it) }
        return store.verified(code)
    }

    fun resolveOptionalStagedInput(app: Context, name: String): ByteArray? =
        app.getExternalFilesDir(null)?.resolve("engine-test-inputs/$name")
            ?.takeIf { it.isFile && it.length() > 0 }
            ?.readBytes()

    fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    fun engineRouteRequest(path: String, range: String? = null): WebResourceRequest =
        object : WebResourceRequest {
            override fun getUrl(): Uri = Uri.parse("https://localhost$path")
            override fun isForMainFrame(): Boolean = false
            override fun isRedirect(): Boolean = false
            override fun hasGesture(): Boolean = false
            override fun getMethod(): String = "GET"
            override fun getRequestHeaders(): Map<String, String> =
                if (range == null) emptyMap() else mapOf("Range" to range)
        }
}
