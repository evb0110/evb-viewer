package com.evbviewer.app.engine;

import android.os.ParcelFileDescriptor;

// Private, app-UID only. Invoke on a worker thread. A successful submit means
// the service owns a durable copy, not just a descriptor into the renderer.
interface IEngine {
    String capabilities();
    String probeSandbox();
    void importModel(String code, in ParcelFileDescriptor data);
    void submit(String id, String kind, String optionsJson, in ParcelFileDescriptor input);
    void resume();
    boolean cancel(String id);
    String status(String id);
    String[] pendingOutputs();
    ParcelFileDescriptor openOutput(String id);
    void acknowledge(String id);
    int prune();
}
