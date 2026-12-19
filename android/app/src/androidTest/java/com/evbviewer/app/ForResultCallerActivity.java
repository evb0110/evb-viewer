package com.evbviewer.app;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Paint;
import android.graphics.pdf.PdfDocument;
import android.net.Uri;
import android.os.Bundle;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.ArrayList;

/**
 * Opens its own PDFs in the viewer the way Telegram does: from its own task, with
 * startActivityForResult and only a read grant. Uses framework classes only, because
 * it runs in the test APK's process. Launch with evb-probe://open?action=view&names=a.pdf
 * (action is view, send, send_multiple, or close to remove its task).
 */
public final class ForResultCallerActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (state != null) return;
        Uri link = getIntent().getData();
        String action = link.getQueryParameter("action");
        if ("close".equals(action)) {
            finishAndRemoveTask();
            return;
        }
        ArrayList<Uri> uris = new ArrayList<>();
        for (String name : link.getQueryParameter("names").split(",")) {
            write(name);
            uris.add(new Uri.Builder().scheme("content").authority(getPackageName() + ".probe").appendPath(name).build());
        }
        Intent open;
        if ("view".equals(action)) {
            open = new Intent(Intent.ACTION_VIEW).setDataAndType(uris.get(0), "application/pdf");
        } else if ("send".equals(action)) {
            open = new Intent(Intent.ACTION_SEND).setType("application/pdf").putExtra(Intent.EXTRA_STREAM, uris.get(0));
        } else if ("send_multiple".equals(action)) {
            open = new Intent(Intent.ACTION_SEND_MULTIPLE).setType("application/pdf")
                .putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris);
        } else {
            throw new IllegalArgumentException("Unknown action");
        }
        // The viewer under test, never another PDF app on the device.
        open.setPackage(getPackageName().replaceFirst("\\.test$", ""));
        open.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        startActivityForResult(open, 500);
    }

    private void write(String name) {
        PdfDocument pdf = new PdfDocument();
        try (FileOutputStream out = new FileOutputStream(ProbeDocumentProvider.file(getFilesDir(), name))) {
            PdfDocument.Page page = pdf.startPage(new PdfDocument.PageInfo.Builder(300, 200, 1).create());
            Paint paint = new Paint();
            paint.setTextSize(18);
            page.getCanvas().drawText(name, 20, 100, paint);
            pdf.finishPage(page);
            pdf.writeTo(out);
        } catch (IOException e) {
            throw new IllegalStateException("Cannot write the probe PDF", e);
        } finally {
            pdf.close();
        }
    }
}
