package com.evbviewer.app;

import android.app.Activity;
import android.content.ClipData;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.DataInputStream;
import java.io.FileOutputStream;
import java.io.IOException;

/**
 * Runs outside the viewer's UID via the Sharesheet. Use only framework classes:
 * the standalone test APK doesn't load the viewer's Kotlin runtime.
 */
public final class ShareProbeActivity extends Activity {
    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            if (!"ranchu".equals(Build.HARDWARE) && !"goldfish".equals(Build.HARDWARE)) return;
            Intent send = getIntent();
            Uri stream = send.getParcelableExtra(Intent.EXTRA_STREAM);
            if (stream == null || !"content".equals(stream.getScheme()) ||
                !"com.evbviewer.app.documents".equals(stream.getAuthority())) return;
            ClipData clip = send.getClipData();
            int grants = Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION |
                Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION;
            if (!Intent.ACTION_SEND.equals(send.getAction()) || !"application/pdf".equals(send.getType()) ||
                !"application/pdf".equals(getContentResolver().getType(stream)) ||
                clip == null || clip.getItemCount() != 1 || !stream.equals(clip.getItemAt(0).getUri()) ||
                (send.getFlags() & grants) != Intent.FLAG_GRANT_READ_URI_PERMISSION) {
                throw new AssertionError("Expected one read-only PDF stream");
            }
            String[] columns = {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
            try (Cursor row = getContentResolver().query(stream, columns, null, null, null)) {
                if (row == null || !row.moveToFirst()) throw new AssertionError("Missing stream metadata");
                String name = row.getString(0);
                if (!name.matches("EVB-[0-9a-f-]{36}\\.pdf")) return;
                long size = row.getLong(1);
                if (size < 1 || size > 1_048_576) throw new AssertionError("Unexpected fixture size");
                try (ParcelFileDescriptor ignored = getContentResolver().openFileDescriptor(stream, "rw")) {
                    throw new AssertionError("Expected a read-only share");
                } catch (SecurityException expected) {
                    // Non-truncating write access must actually be denied.
                }
                byte[] bytes = new byte[(int) size];
                try (DataInputStream input = new DataInputStream(getContentResolver().openInputStream(stream))) {
                    input.readFully(bytes);
                    if (input.read() != -1) throw new AssertionError("Incorrect stream size");
                }
                try (FileOutputStream copy = openFileOutput(name, MODE_PRIVATE)) {
                    copy.write(bytes);
                }
            }
        } catch (IOException e) {
            throw new AssertionError("Cannot read the shared PDF", e);
        } finally {
            finish();
        }
    }
}
