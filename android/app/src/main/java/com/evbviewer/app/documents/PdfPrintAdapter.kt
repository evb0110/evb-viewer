package com.evbviewer.app.documents

import android.os.Bundle
import android.os.CancellationSignal
import android.os.ParcelFileDescriptor
import android.print.PageRange
import android.print.PrintAttributes
import android.print.PrintDocumentAdapter
import android.print.PrintDocumentInfo
import java.io.File
import java.util.concurrent.Executors

/** The renderer supplies a complete, laid-out PDF rather than HTML. */
internal class PdfPrintAdapter(private val file: File) : PrintDocumentAdapter() {
    private val worker = Executors.newSingleThreadExecutor()

    override fun onLayout(
        old: PrintAttributes?, current: PrintAttributes, cancel: CancellationSignal,
        callback: LayoutResultCallback, extras: Bundle?,
    ) {
        if (cancel.isCanceled) return callback.onLayoutCancelled()
        val info = PrintDocumentInfo.Builder(file.name)
            .setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT)
            .setPageCount(PrintDocumentInfo.PAGE_COUNT_UNKNOWN).build()
        callback.onLayoutFinished(info, current != old)
    }

    override fun onWrite(
        pages: Array<out PageRange>, destination: ParcelFileDescriptor, cancel: CancellationSignal,
        callback: WriteResultCallback,
    ) {
        worker.execute {
            try {
                ParcelFileDescriptor.AutoCloseOutputStream(destination).use { output ->
                    file.inputStream().use { input ->
                        val buffer = ByteArray(64 * 1024)
                        while (!cancel.isCanceled) {
                            val n = input.read(buffer)
                            if (n < 0) break
                            output.write(buffer, 0, n)
                        }
                    }
                }
                if (cancel.isCanceled) callback.onWriteCancelled() else callback.onWriteFinished(arrayOf(PageRange.ALL_PAGES))
            } catch (_: Exception) {
                if (cancel.isCanceled) callback.onWriteCancelled() else callback.onWriteFailed(null)
            }
        }
    }

    override fun onFinish() {
        worker.execute { file.delete() }
        worker.shutdown()
    }
}
