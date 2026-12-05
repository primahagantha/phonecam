package com.phonecam.camera.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CameraFront
import androidx.compose.material.icons.filled.CameraRear
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.PhotoCamera
import androidx.compose.material.icons.filled.Videocam
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.phonecam.camera.R
import com.phonecam.camera.camera.VideoPreset
import com.phonecam.camera.protocol.CameraInfo
import com.phonecam.camera.session.SessionState
import com.phonecam.camera.session.appliedScreenMode
import com.phonecam.camera.session.appliedTorch
import com.phonecam.camera.ui.theme.PhoneCamShapes
import com.phonecam.camera.ui.theme.PhoneCamStudioTheme

/**
 * Camera switcher card gated on hardware [CameraInfo].
 */
@Composable
fun CameraControlCard(
    state: SessionState,
    onSelectCamera: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val camera = state.activeCamera

    SectionCard(
        title = stringResource(R.string.section_camera),
        subtitle = stringResource(R.string.camera_owner_note),
        modifier = modifier,
    ) {
        if (state.capabilities.isEmpty()) {
            EmptyState(stringResource(R.string.camera_loading))
            return@SectionCard
        }

        SectionLabel(stringResource(R.string.label_camera_in_use))
        CameraPicker(
            cameras = state.capabilities,
            selectedId = camera?.id,
            onSelect = onSelectCamera,
        )
    }
}

/**
 * ISO request presets for the manual-exposure pills.
 *
 * Every value is one the Android code/tests already use (the sensor-range
 * example in `ProControlsF4Test`: 50..3200 with 200/400/800 exercised); the
 * camera's real `SENSOR_INFO_SENSITIVITY_RANGE` is not exposed to this UI, so
 * these are stated as *requests* in the card and `CameraController` clamps
 * (or drops) them per sensor — no HAL range is invented here.
 */
internal val MANUAL_ISO_PRESETS: List<Int> = listOf(50, 200, 400, 800, 3200)

/**
 * Shutter request presets (nanoseconds) for the manual-exposure pills, from
 * the same verified source as [MANUAL_ISO_PRESETS]: the exposure-time range
 * example in `ProControlsF4Test` (100_000..100_000_000 ns, with 8_333_333 and
 * 16_666_667 exercised). Requests only — `CameraController` clamps to the
 * advertised `SENSOR_INFO_EXPOSURE_TIME_RANGE`.
 */
internal val MANUAL_SHUTTER_PRESETS_NS: List<Long> =
    listOf(100_000L, 8_333_333L, 16_666_667L, 100_000_000L)

/** Pill label for a shutter request: the preset fractions, or auto/raw ns. */
internal fun manualShutterLabel(exposureTimeNs: Long?): String = when (exposureTimeNs) {
    null -> "Auto"
    100_000L -> "1/10000"
    8_333_333L -> "1/120"
    16_666_667L -> "1/60"
    100_000_000L -> "1/10"
    else -> "${exposureTimeNs}ns"
}

/**
 * Pro controls card: manual ISO/shutter pills plus AE/AF lock toggles for the
 * live session. This is the first UI caller of the view model's
 * `setManualExposure` / `setAeLocked` / `setAfLocked` entry points (forwarded
 * over `ProControlBridge` to the session-owned controller).
 *
 * Labels are literal here, not `strings.xml` resources, for the same reason
 * `PhoneCamViewModel` keeps `PRO_CONTROLS_LOCKED_REASON` in code: this change
 * owns the screen/view-model files, not the resources. ISO/shutter/AE/AF are
 * camera terms the existing capability rows already use untranslated.
 *
 * While [proControlsLocked] (a constrained 60 fps high-speed session) is set,
 * every control is disabled and [proControlsLockReason] is shown verbatim —
 * the same honest-state rule the view model states for `proControlsLocked`.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ProControlsCard(
    proControlsLocked: Boolean,
    proControlsLockReason: String?,
    manualExposureTimeNs: Long?,
    manualSensitivityIso: Int?,
    aeLocked: Boolean,
    afLocked: Boolean,
    onSetManualExposureTimeNs: (Long?) -> Unit = {},
    onSetManualSensitivityIso: (Int?) -> Unit = {},
    onSetAeLocked: (Boolean) -> Unit = {},
    onSetAfLocked: (Boolean) -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val controlsEnabled = !proControlsLocked

    SectionCard(
        title = "Pro exposure & locks",
        subtitle = "Manual ISO/shutter and AE/AF locks for the live session",
        modifier = modifier,
    ) {
        if (proControlsLocked) {
            proControlsLockReason?.let { Hint(it) }
        }

        ProLockToggleRow(
            title = "AE lock",
            body = "Hold the current auto-exposure settings",
            checked = aeLocked,
            enabled = controlsEnabled,
            onCheckedChange = onSetAeLocked,
        )
        ProLockToggleRow(
            title = "AF lock",
            body = "Freeze focus where it is now",
            checked = afLocked,
            enabled = controlsEnabled,
            onCheckedChange = onSetAfLocked,
        )

        Hairline()
        SectionLabel("Manual ISO (request)")
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val autoSelected = manualSensitivityIso == null
            VideoSelectPill(
                label = "Auto",
                selected = autoSelected,
                enabled = controlsEnabled,
                onClick = { if (!autoSelected) onSetManualSensitivityIso(null) },
            )
            MANUAL_ISO_PRESETS.forEach { iso ->
                val selected = manualSensitivityIso == iso
                VideoSelectPill(
                    label = "ISO $iso",
                    selected = selected,
                    enabled = controlsEnabled,
                    onClick = { if (!selected) onSetManualSensitivityIso(iso) },
                )
            }
        }

        SectionLabel("Manual shutter (request)")
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val autoSelected = manualExposureTimeNs == null
            VideoSelectPill(
                label = "Auto",
                selected = autoSelected,
                enabled = controlsEnabled,
                onClick = { if (!autoSelected) onSetManualExposureTimeNs(null) },
            )
            MANUAL_SHUTTER_PRESETS_NS.forEach { shutterNs ->
                val selected = manualExposureTimeNs == shutterNs
                VideoSelectPill(
                    label = manualShutterLabel(shutterNs),
                    selected = selected,
                    enabled = controlsEnabled,
                    onClick = { if (!selected) onSetManualExposureTimeNs(shutterNs) },
                )
            }
        }

        Hint(
            "Requests only: the camera controller clamps ISO and shutter to " +
                "this sensor's advertised range, and drops a dimension the " +
                "camera does not advertise.",
        )
    }
}

/** One label/body + switch row (AE/AF lock), modelling the preview toggle row. */
@Composable
private fun ProLockToggleRow(
    title: String,
    body: String,
    checked: Boolean,
    enabled: Boolean,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(
                text = title,
                style = MaterialTheme.typography.titleSmall,
                color = MaterialTheme.colorScheme.onSurface,
            )
            Text(
                text = body,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Switch(checked = checked, onCheckedChange = onCheckedChange, enabled = enabled)
    }
}

internal data class ResolutionPillOption(
    val wireValue: String,
    val labelRes: Int,
)

/**
 * Pure helper computing the interactive Resolution pill options for [camera]:
 * `Auto`, plus supported tiers among `4K`, `1440p`, `1080p`, `720p`, `480p`.
 */
internal fun availableResolutionPills(camera: CameraInfo?): List<ResolutionPillOption> {
    val result = mutableListOf(ResolutionPillOption("auto", R.string.resolution_auto))
    if (camera == null || camera.resolutions.isEmpty()) return result

    val parsed = camera.resolutions.mapNotNull { raw ->
        VideoPreset.parseResolution(raw)?.let { (w, h) ->
            val lw = maxOf(w, h)
            val lh = minOf(w, h)
            Triple(lw, lh, "${lw}x$lh")
        }
    }.distinctBy { it.third }

    fun findTier(targetH: Int, preferredW: Int): String? =
        parsed.firstOrNull { it.first == preferredW && it.second == targetH }?.third
            ?: parsed.firstOrNull { it.second == targetH }?.third

    findTier(2160, 3840)?.let { result += ResolutionPillOption(it, R.string.resolution_4k) }
    findTier(1440, 2560)?.let { result += ResolutionPillOption(it, R.string.resolution_1440p) }
    findTier(1080, 1920)?.let { result += ResolutionPillOption(it, R.string.resolution_1080p) }
    findTier(720, 1280)?.let { result += ResolutionPillOption(it, R.string.resolution_720p) }
    findTier(480, 640)?.let { result += ResolutionPillOption(it, R.string.resolution_480p) }
    return result
}

/**
 * Maximum verified FPS for the currently selected resolution on [camera].
 *
 * The per-size map is authoritative: a camera that reaches 60 fps at 720p does
 * not reach it at 4K, so a missing entry for an explicit resolution must not
 * fall back to the camera-wide maximum (which is exactly how the 60 fps pill
 * stayed lit after the user switched to 4K). Keys are matched
 * landscape-normalised in either orientation, because capability maps have
 * been probed with both `3840x2160` and `2160x3840` spellings. Only an empty
 * per-size map (no probe data at all) may fall back to the camera-wide list.
 */
internal fun maxFpsForSelectedResolution(camera: CameraInfo?, requestedResolution: String): Int {
    if (camera == null) return 30
    if (requestedResolution.equals("auto", ignoreCase = true)) {
        return camera.resolutionMaxFps.values.maxOrNull() ?: camera.fps.maxOrNull() ?: 30
    }
    val parsed = VideoPreset.parseResolution(requestedResolution)
    val key = if (parsed != null) "${maxOf(parsed.first, parsed.second)}x${minOf(parsed.first, parsed.second)}" else requestedResolution
    val reversedKey = if (parsed != null) "${minOf(parsed.first, parsed.second)}x${maxOf(parsed.first, parsed.second)}" else requestedResolution
    camera.resolutionMaxFps[key]?.let { return it }
    camera.resolutionMaxFps[reversedKey]?.let { return it }
    if (camera.resolutionMaxFps.isNotEmpty()) return 30
    return camera.fps.maxOrNull() ?: 30
}

/**
 * The frame rate the UI may honestly show as selected for the chosen resolution.
 *
 * While streaming, the negotiated [negotiatedFps] (`SessionState.actualFps`)
 * wins: it is what the encoder really configured. Otherwise the request is
 * capped at the verified maximum for this resolution, so a stale 60 fps
 * request carried over from a lower resolution can never light the 60 fps
 * pill at 4K (max 30 there) — it resolves to that cap instead.
 */
internal fun effectiveFpsForPill(
    requestedFps: Int?,
    selectedResMaxFps: Int,
    negotiatedFps: Int? = null,
): Int? {
    if (negotiatedFps != null && negotiatedFps > 0) return negotiatedFps
    val requested = requestedFps ?: return null
    if (requested <= 0) return null
    return minOf(requested, selectedResMaxFps.coerceAtLeast(1))
}

/**
 * The fps to send when the user switches resolution: keep the request only
 * when this resolution can actually do it, otherwise drop to auto (`null`)
 * and let the resolver pick the best supported rate instead of re-asserting
 * an impossible 60 fps at (say) 4K.
 */
internal fun cappedFpsForResolution(requestedFps: Int?, maxFpsForResolution: Int): Int? =
    requestedFps?.takeIf { it > 0 && it <= maxFpsForResolution }

/**
 * Highest standard resolution tier on [camera] that supports at least 60 fps, or `null` if none.
 */
internal fun highest60FpsLabelRes(camera: CameraInfo?): Int? {
    if (camera == null) return null
    val max60Height = camera.resolutionMaxFps.entries
        .filter { it.value >= 60 }
        .mapNotNull { VideoPreset.parseResolution(it.key)?.let { (w, h) -> minOf(w, h) } }
        .maxOrNull() ?: return null
    return when {
        max60Height >= 2160 -> R.string.resolution_4k
        max60Height >= 1440 -> R.string.resolution_1440p
        max60Height >= 1080 -> R.string.resolution_1080p
        max60Height >= 720 -> R.string.resolution_720p
        else -> R.string.resolution_480p
    }
}

/**
 * Interactive Output settings card: separate Resolution & Frame Rate pill selectors
 * plus live desktop-synced picture settings summary.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun OutputCard(
    state: SessionState,
    onSetVideo: (resolution: String, fps: Int?) -> Unit = { _, _ -> },
    modifier: Modifier = Modifier,
) {
    val camera = state.activeCamera
    val resolutionOptions = availableResolutionPills(camera)
    val selectedRes = state.requestedResolution.ifBlank { "auto" }
    val selectedResMaxFps = maxFpsForSelectedResolution(camera, selectedRes)
    val cameraSupports60Anywhere = camera != null &&
        (camera.fps.contains(60) || camera.resolutionMaxFps.values.any { it >= 60 })
    val best60LabelRes = highest60FpsLabelRes(camera)

    SectionCard(
        title = stringResource(R.string.section_output),
        subtitle = stringResource(R.string.video_controls_note),
        modifier = modifier,
    ) {
        // --- Separate Resolution Pill Selector ---
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            SectionLabel(stringResource(R.string.control_resolution))
            if (state.isStreaming && !state.actualResolution.isNullOrBlank()) {
                Text(
                    text = stringResource(
                        R.string.output_active_badge,
                        state.actualResolution,
                    ),
                    style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                    color = PhoneCamStudioTheme.colors.live,
                )
            }
        }
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            resolutionOptions.forEach { option ->
                val isSelected = selectedRes.equals(option.wireValue, ignoreCase = true)
                VideoSelectPill(
                    label = stringResource(option.labelRes),
                    selected = isSelected,
                    enabled = true,
                    onClick = {
                        if (!isSelected) {
                            // Do not carry a 60 fps request into a resolution whose
                            // verified maximum is lower (e.g. 4K30): drop to auto
                            // for this resolution instead of re-asserting 60.
                            onSetVideo(
                                option.wireValue,
                                cappedFpsForResolution(
                                    state.requestedFps,
                                    maxFpsForSelectedResolution(camera, option.wireValue),
                                ),
                            )
                        }
                    },
                )
            }
        }

        // --- Separate Frame Rate Pill Selector ---
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            SectionLabel(stringResource(R.string.control_frame_rate))
            if (state.isStreaming && state.actualFps != null) {
                val fpsMismatch = state.requestedFps != null && state.actualFps != state.requestedFps
                Text(
                    text = stringResource(
                        R.string.output_active_badge,
                        stringResource(R.string.format_fps, state.actualFps),
                    ),
                    style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                    color = if (fpsMismatch) MaterialTheme.colorScheme.tertiary else PhoneCamStudioTheme.colors.live,
                )
            }
        }
        val fpsCandidates = listOf<Int?>(null, 24, 30, 60)
        // The pill reflects the negotiated fps for the selected resolution
        // (actualFps while streaming, otherwise the request capped at that
        // resolution's verified maximum), never a bare assumption of 60.
        val negotiatedFps = if (
            state.isStreaming &&
            state.actualFps != null &&
            (
                selectedRes.equals("auto", ignoreCase = true) ||
                    state.actualResolution.isNullOrBlank() ||
                    state.actualResolution.equals(selectedRes, ignoreCase = true)
                )
        ) {
            state.actualFps
        } else {
            null
        }
        val effectiveFps = effectiveFpsForPill(
            requestedFps = state.requestedFps,
            selectedResMaxFps = selectedResMaxFps,
            negotiatedFps = negotiatedFps,
        )
        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            fpsCandidates.forEach { fpsOption ->
                val isSelected = effectiveFps == fpsOption
                val supported = when (fpsOption) {
                    null -> true
                    60 -> selectedResMaxFps >= 60
                    else -> camera == null ||
                        camera.fps.isEmpty() ||
                        camera.fps.contains(fpsOption) ||
                        selectedResMaxFps >= fpsOption
                }
                val label = if (fpsOption == null) {
                    stringResource(R.string.fps_auto)
                } else {
                    stringResource(R.string.format_fps, fpsOption)
                }
                VideoSelectPill(
                    label = label,
                    selected = isSelected,
                    enabled = supported,
                    onClick = {
                        if (supported && !isSelected) {
                            onSetVideo(selectedRes, fpsOption)
                        }
                    },
                )
            }
        }

        if (selectedResMaxFps < 60) {
            val hintText = if (cameraSupports60Anywhere && best60LabelRes != null) {
                stringResource(R.string.fps_60_requires_lower_res, stringResource(best60LabelRes))
            } else {
                stringResource(R.string.fps_60_unavailable)
            }
            Hint(hintText)
        }

        Hairline()
        OutputSettings(state = state)
    }
}

@Composable
private fun VideoSelectPill(
    label: String,
    selected: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    // A disabled pill must never look selected: enabled gates the lit style,
    // so an unsupported 60 fps at the chosen resolution stays dim even if a
    // stale request still names it.
    val container = when {
        selected && enabled -> MaterialTheme.colorScheme.primaryContainer
        enabled -> MaterialTheme.colorScheme.surfaceVariant
        else -> MaterialTheme.colorScheme.surface
    }
    val content = when {
        selected && enabled -> MaterialTheme.colorScheme.onPrimaryContainer
        enabled -> MaterialTheme.colorScheme.onSurface
        else -> MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.45f)
    }
    val borderColor = when {
        selected && enabled -> MaterialTheme.colorScheme.primary
        enabled -> MaterialTheme.colorScheme.outline
        else -> MaterialTheme.colorScheme.outlineVariant
    }

    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = PhoneCamShapes.Chip,
        color = container,
        contentColor = content,
        border = BorderStroke(if (selected) 1.5.dp else 1.dp, borderColor),
        tonalElevation = 0.dp,
        modifier = Modifier.heightIn(min = 48.dp),
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"),
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun OutputSettings(state: SessionState) {
    val context = LocalContext.current
    val studio = PhoneCamStudioTheme.colors

    LabeledValue(
        label = stringResource(R.string.control_quality_mode),
        value = qualityModeLabel(context, state.qualityMode),
    )
    LabeledValue(
        label = stringResource(R.string.control_mirror),
        value = stringResource(if (state.mirror) R.string.value_yes else R.string.value_no),
    )
    LabeledValue(
        label = stringResource(R.string.control_rotation),
        value = stringResource(R.string.rotation_degrees, state.rotation),
    )
    LabeledValue(
        label = stringResource(R.string.control_zoom),
        value = stringResource(R.string.zoom_factor, state.zoom),
    )
    LabeledValue(
        label = stringResource(R.string.control_screen_mode),
        value = screenModeLabel(context, state.appliedScreenMode()),
    )
    LabeledValue(
        label = stringResource(R.string.control_anti_flicker),
        value = stringResource(
            when (state.antiFlicker.lowercase()) {
                "50hz" -> R.string.anti_flicker_50hz
                "60hz" -> R.string.anti_flicker_60hz
                "off" -> R.string.anti_flicker_off
                else -> R.string.anti_flicker_auto
            },
        ),
    )
    if (state.appliedTorch()) {
        LabeledValue(
            label = stringResource(R.string.control_torch),
            value = stringResource(R.string.value_on),
            valueColor = studio.live,
        )
    }
}

@Composable
private fun CameraPicker(
    cameras: List<CameraInfo>,
    selectedId: String?,
    onSelect: (String) -> Unit,
) {
    val context = LocalContext.current
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(
            modifier = Modifier.horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            cameras.forEach { camera ->
                val selected = camera.id == selectedId
                val reason = cameraUnavailableReason(context, camera)
                CameraTile(
                    camera = camera,
                    allCameras = cameras,
                    selected = selected,
                    enabled = reason == null,
                    onClick = { onSelect(camera.id) },
                )
            }
        }
        cameras.forEach { camera ->
            cameraUnavailableReason(context, camera)?.let { reason ->
                EmptyState(text = "${cameraLabel(context, camera, cameras)}: $reason")
            }
        }
    }
}

@Composable
private fun CameraTile(
    camera: CameraInfo,
    allCameras: List<CameraInfo>,
    selected: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    val context = LocalContext.current
    val icon = cameraIcon(camera)
    val label = cameraLabel(context, camera, allCameras)
    val description = stringResource(
        if (selected) R.string.camera_switch_selected else R.string.camera_switch_action,
        label,
    )
    val container = if (selected) {
        MaterialTheme.colorScheme.primaryContainer
    } else {
        MaterialTheme.colorScheme.surfaceVariant
    }
    val content = if (selected) {
        MaterialTheme.colorScheme.onPrimaryContainer
    } else {
        MaterialTheme.colorScheme.onSurface
    }
    val borderColor = if (selected) {
        MaterialTheme.colorScheme.primary
    } else {
        MaterialTheme.colorScheme.outline
    }

    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = PhoneCamShapes.Panel,
        color = container,
        contentColor = content,
        border = BorderStroke(if (selected) 1.5.dp else 1.dp, borderColor),
        tonalElevation = 0.dp,
        modifier = Modifier
            .widthIn(min = 128.dp)
            .semantics { contentDescription = description },
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(imageVector = icon, contentDescription = null, modifier = Modifier.size(34.dp))
            Text(
                text = label,
                style = MaterialTheme.typography.titleSmall,
                textAlign = TextAlign.Center,
            )
            Text(
                text = stringResource(
                    if (selected) R.string.camera_tile_in_use else R.string.camera_tile_switch,
                ),
                style = MaterialTheme.typography.bodySmall,
                color = if (selected) content else MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        }
    }
}

private fun cameraIcon(camera: CameraInfo) = when (camera.facing) {
    "front" -> Icons.Filled.CameraFront
    "back" -> Icons.Filled.CameraRear
    "external" -> Icons.Filled.Videocam
    else -> Icons.Filled.PhotoCamera
}

@Composable
private fun CapabilityList(camera: CameraInfo?) {
    CapabilityRow(
        label = stringResource(R.string.control_torch),
        supported = camera?.torch == true,
        reason = stringResource(R.string.reason_no_flash),
    )
    CapabilityRow(
        label = stringResource(R.string.control_focus),
        supported = camera?.focus == true,
        reason = stringResource(R.string.reason_no_focus),
    )
    CapabilityRow(
        label = stringResource(R.string.control_exposure),
        supported = camera?.exposure == true,
        reason = stringResource(R.string.reason_no_exposure),
    )
    CapabilityRow(
        label = stringResource(R.string.control_white_balance),
        supported = camera?.whiteBalance == true,
        reason = stringResource(R.string.reason_no_white_balance),
    )
    CapabilityRow(
        label = stringResource(R.string.control_zoom),
        supported = camera?.zoom == true,
        reason = stringResource(R.string.reason_no_zoom),
    )
}

@Composable
private fun CapabilityRow(label: String, supported: Boolean, reason: String) {
    val studio = PhoneCamStudioTheme.colors
    val tint = if (supported) {
        studio.live
    } else {
        MaterialTheme.colorScheme.onSurfaceVariant
    }
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Icon(
                imageVector = if (supported) Icons.Filled.Check else Icons.Filled.Close,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = label,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurface,
                modifier = Modifier.weight(1f),
            )
            Text(
                text = stringResource(
                    if (supported) R.string.capability_available else R.string.capability_unavailable,
                ),
                style = MaterialTheme.typography.bodySmall,
                color = tint,
            )
        }
        if (!supported) {
            EmptyState(text = reason)
        }
    }
}

@Composable
fun CameraCapabilitySection(camera: CameraInfo?, modifier: Modifier = Modifier) {
    val context = LocalContext.current
    SectionCard(
        title = stringResource(R.string.camera_capabilities_title),
        subtitle = if (camera != null) stringResource(R.string.camera_capabilities_note) else null,
        modifier = modifier,
    ) {
        if (camera == null) {
            EmptyState(stringResource(R.string.capability_none))
            return@SectionCard
        }

        CapabilityList(camera)

        Hairline()
        SectionLabel(stringResource(R.string.capability_resolutions))
        if (camera.resolutions.isEmpty()) {
            EmptyState(stringResource(R.string.capability_none))
        } else {
            TokenRow(
                tokens = camera.resolutions.map { resolutionLabel(context, it) },
                maxPerRow = 2,
                stateOf = { TokenState.Available },
            )
        }

        SectionLabel(stringResource(R.string.capability_fps))
        if (camera.fps.isEmpty()) {
            EmptyState(stringResource(R.string.capability_none))
        } else {
            TokenRow(
                tokens = camera.fps.map { stringResource(R.string.format_fps, it) },
                maxPerRow = 3,
                stateOf = { TokenState.Available },
            )
        }

        Hairline()
        LabeledValue(
            label = stringResource(R.string.capability_zoom),
            value = stringResource(R.string.zoom_factor, camera.maxZoom),
        )
        LabeledValue(
            label = stringResource(R.string.capability_orientation),
            value = stringResource(R.string.rotation_degrees, camera.orientationDegrees),
        )
    }
}
