package com.evbviewer.app.ota

import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.util.concurrent.atomic.AtomicBoolean
import java.util.zip.GZIPInputStream
import java.util.zip.ZipInputStream
import org.json.JSONArray
import org.json.JSONObject

// Exactly one side can win: cancellation, or the final pending-slot write.
// No network call or disk sync needs to block the main thread to decide it.
internal class PublicationGate {
    private val open = AtomicBoolean(true)
    fun claim() = open.compareAndSet(true, false)
}

internal fun File.syncDir() = FileChannel.open(toPath()).use { it.force(true) }
internal fun File.atomicWrite(bytes: ByteArray) {
    val temp = File(parentFile, name + ".tmp")
    FileOutputStream(temp).use { it.write(bytes); it.fd.sync() }
    Files.move(temp.toPath(), toPath(), ATOMIC_MOVE)
    parentFile!!.syncDir()
}

internal fun InputStream.copyExact(output: FileOutputStream, size: Long, progress: (Long) -> Unit = {}) {
    val buffer = ByteArray(65536)
    var total = 0L
    while (true) {
        val count = read(buffer)
        if (count == -1) break
        total += count
        require(total <= size)
        try {
            output.write(buffer, 0, count)
        } catch (failure: java.io.IOException) {
            throw IllegalStateException("Cannot write update cache", failure)
        }
        progress(total)
    }
    require(total == size)
    try {
        output.fd.sync()
    } catch (failure: java.io.IOException) {
        throw IllegalStateException("Cannot sync update cache", failure)
    }
}

internal interface Artifacts {
    fun blob(asset: Asset, consume: (InputStream) -> Unit)
    fun blob(bundle: Bundle, asset: Asset, consume: (InputStream) -> Unit) = blob(asset, consume)
    fun zip(bundle: Bundle, consume: (InputStream) -> Unit)
}

internal enum class StageResult { STAGED, DEFERRED, WITHDRAWN }

internal class BackgroundTransfer(
    val maxBytes: Long,
    val canTransfer: () -> Boolean,
    val stillCurrent: () -> Boolean,
)

internal class SlotStore(
    private val root: File,
    private val verifier: ManifestVerifier,
    private val embedded: ((String) -> InputStream)? = null,
    private val link: (File, File) -> Unit,
) {
    private val stateFile = File(root, "state.json")
    private val cas = File(root, "cas/sha256")
    fun state(): BootState = if (!stateFile.exists()) BootState() else BootState.parse(JSONObject(stateFile.readText()))
    fun persist(state: BootState) {
        root.mkdirs()
        stateFile.atomicWrite(state.json().toString().toByteArray())
    }
    // Update the preference and clear an unused boot pointer in one durable
    // publication. Keeping the active slot, floors and schema writes is vital
    // while the newly chosen track has no eligible upgrade.
    fun switchTrack(expected: ChannelSelection, track: UpdateTrack): ChannelSelection = synchronized(Ota) {
        val saved = state()
        require(saved.selection == expected)
        if (saved.selection.track == track) return@synchronized saved.selection
        require(saved.pending != saved.active && saved.bootAttempts == 0)
        val next = ChannelSelection(track, Math.addExact(expected.epoch, 1))
        persist(saved.copy(pending = null, candidate = null, selection = next))
        next
    }

    // A skipped/withdrawn *staged* bundle has never executed. Unpublish the
    // pointer before acknowledging the decision. Never cancel probation this
    // way: an already-booted slot must use the storage-aware rollback path.
    fun cancelStaged(version: String): Boolean = synchronized(Ota) {
        val saved = state()
        if (saved.candidate != version || saved.pending == null || saved.pending == saved.active ||
            saved.bootAttempts != 0) return@synchronized false
        persist(saved.copy(pending = null, candidate = null))
        true
    }

    private fun slot(name: String) = File(root, "slots/" + name.also { require(it == "A" || it == "B") })
    fun publicDir(name: String) = File(slot(name), "public")
    fun clear() {
        for (name in listOf("A", "B")) slot(name).deleteRecursively()
    }
    private fun manifest(name: String): Bundle {
        val dir = slot(name)
        return verifier.verify(File(dir, "manifest").readBytes(), File(dir, "signature").readBytes())
    }

    // Only the authenticated runtime metadata is needed for the update gate.
    // Actual boot always verifies every retained asset via read().
    fun runningTrack(state: BootState, embedded: UpdateTrack) =
        if (state.active == "apk") embedded else manifest(state.active).runtime.track

    fun read(name: String): Bundle {
        val bundle = manifest(name)
        for (asset in bundle.assets) require(File(publicDir(name), asset.path).matchesDigest(asset.size, asset.hash))
        return bundle
    }
    private fun blob(asset: Asset) = File(cas, asset.hash.take(2) + "/" + asset.hash)

    private fun cache(input: InputStream, asset: Asset) {
        val destination = blob(asset)
        destination.parentFile!!.mkdirs()
        val temp = File(destination.parentFile, "incoming")
        FileOutputStream(temp).use { input.copyExact(it, asset.size) }
        require(temp.matchesDigest(asset.size, asset.hash))
        Files.move(temp.toPath(), destination.toPath(), ATOMIC_MOVE)
        destination.parentFile!!.syncDir()
    }

    private fun unpack(bundle: Bundle, stream: InputStream) {
        val remaining = bundle.assets.associateBy { it.path }.toMutableMap()
        ZipInputStream(stream).use { zip ->
            while (true) {
                val entry = zip.nextEntry ?: break
                val asset = remaining.remove(entry.name) ?: error("Unexpected ZIP entry")
                cache(zip, asset)
            }
        }
        require(remaining.isEmpty())
    }

    // The first OTA after a sideload can reuse unchanged fingerprinted assets
    // directly from the installed APK. Changed bytes are never accepted by name.
    private fun available(asset: Asset): Boolean {
        if (blob(asset).matchesDigest(asset.size, asset.hash)) return true
        val open = embedded ?: return false
        return try {
            open(asset.path).use { cache(it, asset) }
            true
        } catch (_: java.io.FileNotFoundException) {
            false
        } catch (_: IllegalArgumentException) {
            false
        }
    }

    fun stage(
        bundle: Bundle,
        remote: Artifacts,
        background: BackgroundTransfer? = null,
        mayPublish: () -> Boolean = { true },
        publication: PublicationGate? = null,
        progress: (Long, Long) -> Unit,
    ): StageResult {
        val before = state()
        require(before.pending == null && bundle.runtime.version !in before.quarantined)
        require(before.selection.track.accepts(bundle.runtime.track))
        if (before.active != "apk") require(manifest(before.active).runtime.track == bundle.runtime.track)
        require(bundle.runtime.code > before.floor && before.writes.all { it in bundle.runtime.reads })
        val name = if (before.active == "A") "B" else "A"
        val missing = bundle.assets.distinctBy { it.hash }.filterNot(::available)
        val total = missing.sumOf { it.gzSize }
        if (background != null && total > background.maxBytes) return StageResult.DEFERRED
        var downloaded = 0L
        try {
            for (asset in missing) {
                if (background != null && !background.canTransfer()) return StageResult.DEFERRED
                remote.blob(bundle, asset) { stream ->
                    GZIPInputStream(stream).use { cache(it, asset) }
                }
                downloaded += asset.gzSize
                progress(downloaded, total)
            }
        } catch (_: java.io.IOException) {
            // Never turn a small background delta into a full bundle transfer.
            if (background != null) return StageResult.DEFERRED
            remote.zip(bundle) { unpack(bundle, it) }
        }
        // The single updater worker owns this scratch path. Reclaim even a
        // prior interrupted or withdrawn version on the next attempt.
        val staging = File(root, "staging")
        check(staging.deleteRecursively() && staging.mkdirs())
        val public = File(staging, "public")
        for (asset in bundle.assets) {
            val file = File(public, asset.path)
            file.parentFile!!.mkdirs()
            try {
                link(blob(asset), file)
            } catch (_: Exception) {
                blob(asset).inputStream().use { source ->
                    FileOutputStream(file).use { source.copyExact(it, asset.size) }
                }
            }
            require(file.matchesDigest(asset.size, asset.hash))
        }
        staging.walkBottomUp().filter { it.isDirectory }.forEach { it.syncDir() }
        File(staging, "manifest").atomicWrite(bundle.raw)
        File(staging, "signature").atomicWrite(bundle.signature)
        if (background != null) {
            if (!background.canTransfer()) return StageResult.DEFERRED
            if (!background.stillCurrent()) return StageResult.WITHDRAWN
        }
        if (!mayPublish()) return StageResult.WITHDRAWN
        val target = slot(name)
        target.parentFile!!.mkdirs()
        check(target.deleteRecursively())
        Files.move(staging.toPath(), target.toPath(), ATOMIC_MOVE)
        target.parentFile!!.syncDir()
        root.syncDir()
        // Never publish a partial slot, or replace a slot that became active during I/O.
        synchronized(Ota) {
            require(before == state())
            if (publication != null && !publication.claim()) return StageResult.WITHDRAWN
            persist(before.copy(pending = name, candidate = bundle.runtime.version, bootAttempts = 0))
        }
        val keep = bundle.assets.mapTo(mutableSetOf()) { it.hash }
        if (before.active != "apk") read(before.active).assets.mapTo(keep) { it.hash }
        cas.walk().filter { it.isFile && it.name !in keep }.forEach { it.delete() }
        return StageResult.STAGED
    }
}

internal data class BootState(
    val active: String = "apk",
    val lastGood: String = active,
    val pending: String? = null,
    val candidate: String? = null,
    val bootAttempts: Int = 0,
    val quarantined: Set<String> = emptySet(),
    val writes: Set<Int> = emptySet(),
    val floor: Int = 0,
    val embedded: Int = 0,
    val selection: ChannelSelection = ChannelSelection(),
) {
    fun json(): JSONObject = JSONObject().put("active", active).put("lastGood", lastGood)
        .put("pending", pending ?: JSONObject.NULL).put("candidate", candidate ?: JSONObject.NULL)
        .put("bootAttempts", bootAttempts).put("quarantined", JSONArray(quarantined.toList()))
        .put("writes", JSONArray(writes.toList())).put("floor", floor).put("embedded", embedded)
        .put("updateChannel", selection.track.wire).put("updateChannelEpoch", selection.epoch)

    fun rollback() = copy(active = lastGood, pending = null, candidate = null, bootAttempts = 0,
        quarantined = quarantined + requireNotNull(candidate))

    fun start(slot: String, runtime: Runtime): BootState {
        require(writes.all { it in runtime.reads })
        return copy(active = slot, bootAttempts = if (pending != null) bootAttempts + 1 else 0,
            floor = maxOf(floor, runtime.code), writes = writes + runtime.writes)
    }

    fun healthy(runtime: Runtime) = copy(lastGood = active, pending = null, candidate = null,
        bootAttempts = 0, writes = setOf(runtime.writes))

    companion object {
        fun parse(json: JSONObject): BootState {
            val quarantined = json.getJSONArray("quarantined")
            val writes = json.getJSONArray("writes")
            return BootState(json.getString("active"), json.getString("lastGood"),
                if (json.isNull("pending")) null else json.getString("pending"),
                if (json.isNull("candidate")) null else json.getString("candidate"),
                json.getInt("bootAttempts"),
                (0 until quarantined.length()).map { quarantined.getString(it) }.toSet(),
                (0 until writes.length()).map { writes.getInt(it) }.toSet(),
                json.getInt("floor"), json.getInt("embedded"),
                if (json.has("updateChannel") || json.has("updateChannelEpoch")) ChannelSelection(
                    UpdateTrack.parse(json.getString("updateChannel")), json.getLong("updateChannelEpoch"),
                ) else ChannelSelection())
        }
    }
}
