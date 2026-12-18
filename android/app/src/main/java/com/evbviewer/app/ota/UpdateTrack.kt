package com.evbviewer.app.ota

import com.evbviewer.app.BuildConfig

private const val LATEST = "https://evb-viewer.com/api/releases/latest"
private const val MIRROR = "https://vps-420c0bae.vps.ovh.net/api/mss-backend/api/evb-viewer"

internal enum class UpdateTrack(val wire: String) {
    STABLE("stable"),
    NIGHTLY("nightly");

    val latestUrl get() = if (this == NIGHTLY) "$LATEST?channel=nightly" else LATEST
    val mirrorBase get() = if (this == NIGHTLY) "$MIRROR/nightly" else MIRROR
    val mirrorChannelPath get() = "channels/$wire.json"

    fun accepts(releaseTrack: UpdateTrack) = this == NIGHTLY || releaseTrack == this

    companion object {
        fun parse(value: String) = entries.singleOrNull { it.wire == value }
            ?: throw IllegalArgumentException("Unknown update channel")

        val installed get() = parse(BuildConfig.BUILD_CHANNEL)
    }
}

/** Compare both fields. An old job remains stale after switching A→B→A. */
internal data class ChannelSelection(val track: UpdateTrack = UpdateTrack.STABLE, val epoch: Long = 0) {
    init { require(epoch >= 0) }
}
