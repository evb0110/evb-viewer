package com.evbviewer.app.engine;

// Private to the app UID. Jobs cross Binder by opaque snapshot ID.
interface IEngine {
    void submit(String id);
    void resume(String id);
    void pause(String id);
    boolean cancel(String id);
    String status();
    void acknowledge(String id);
}
