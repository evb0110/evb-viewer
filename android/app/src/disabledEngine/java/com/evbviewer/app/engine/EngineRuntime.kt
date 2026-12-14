package com.evbviewer.app.engine

import android.content.Context

// Both normal debug and every release compile this provider, never the QA host.
internal fun engineRuntime(context: Context): IEngineRuntime = UnqualifiedRuntime
