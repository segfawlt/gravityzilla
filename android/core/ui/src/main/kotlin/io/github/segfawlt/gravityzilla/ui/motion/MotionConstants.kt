// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.motion

import androidx.compose.animation.core.AnimationVector
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.SpringSpec
import androidx.compose.animation.core.TwoWayConverter
import androidx.compose.animation.core.VectorizedFiniteAnimationSpec
import androidx.compose.animation.core.tween
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt

data class MotionSpring(val duration: Double, val bounce: Double = 0.0) {
    val omega: Double get() = SpringSolver.parameters(duration, bounce).omega
    val dampingRatio: Float get() = SpringSolver.parameters(duration, bounce).zeta.toFloat()
    val stiffness: Float get() = (omega * omega).toFloat()

    fun <T> spec(visibilityThreshold: T? = null): SpringSpec<T> =
        SpringSpec(
            dampingRatio = dampingRatio,
            stiffness = stiffness,
            visibilityThreshold = visibilityThreshold,
        )

    fun <T> animation(
        reduceMotion: Boolean,
        delaySeconds: Double = 0.0,
        visibilityThreshold: T? = null,
    ): FiniteAnimationSpec<T> {
        if (reduceMotion) return Motion.reducedFadeSpec(delaySeconds)
        val base = spec(visibilityThreshold)
        return if (delaySeconds > 0) delayed(base, delaySeconds) else base
    }
}

object MotionTunables {
    val microInSpring = MotionSpring(duration = 0.26, bounce = 0.15)
    val microOutSpring = MotionSpring(duration = 0.18, bounce = 0.0)
    val layoutSpring = MotionSpring(duration = 0.34, bounce = 0.0)
    val collapseSpring = MotionSpring(duration = 0.26, bounce = 0.0)
    val panelOpenSpring = MotionSpring(duration = 0.40, bounce = 0.10)
    val panelCloseSpring = MotionSpring(duration = 0.30, bounce = 0.0)
    val surfaceSpring = MotionSpring(duration = 0.44, bounce = 0.0)
    val flightSpring = MotionSpring(duration = 0.38, bounce = 0.0)
    const val RELEASE_OMEGA = 28.5
    const val KEYBOARD_DURATION = 0.267

    const val PRESS_DURATION = 0.10
    const val SWAP_IN_DURATION = 0.22
    const val SWAP_OUT_DURATION = 0.14
    const val DIM_DURATION = 0.32
    const val REDUCED_DURATION = 0.20
    const val CONTENT_DELAY = 0.05
    const val STAGGER_STEP = 0.02
    const val STAGGER_CAP = 0.10

    const val PRESS_SCALE = 0.97f
    const val MICRO_IN_SCALE = 0.85f
    const val SWAP_SCALE = 0.96f
    val entranceRise: Dp = 6.dp
    val panelRise: Dp = 10.dp
    const val BREATH_PERIOD = 1.70
    const val SWEEP_PERIOD = 1.60
}

object Motion {
    val press = MotionRole.Press
    val microIn = MotionRole.MicroIn
    val microOut = MotionRole.MicroOut
    val swap = MotionRole.Swap
    val layout = MotionRole.Layout
    val collapse = MotionRole.Collapse
    val panelOpen = MotionRole.PanelOpen
    val panelClose = MotionRole.PanelClose
    val surface = MotionRole.Surface
    val release = MotionRole.Release
    val flight = MotionRole.Flight
    val keyboard = MotionRole.Keyboard
    val dim = MotionRole.Dim
    val reduced = MotionRole.Reduced

    val EaseInOut = CubicBezierEasing(0.42f, 0f, 0.58f, 1f)
    val EaseOut = CubicBezierEasing(0f, 0f, 0.58f, 1f)

    fun <T> reducedFadeSpec(delaySeconds: Double = 0.0): FiniteAnimationSpec<T> =
        tween(
            durationMillis = millis(MotionTunables.REDUCED_DURATION),
            delayMillis = millis(delaySeconds),
            easing = EaseInOut,
        )

    fun <T> easeOut(
        seconds: Double,
        delaySeconds: Double = 0.0,
        reduceMotion: Boolean = false,
    ): FiniteAnimationSpec<T> =
        if (reduceMotion) reducedFadeSpec(delaySeconds)
        else tween(durationMillis = millis(seconds), delayMillis = millis(delaySeconds), easing = EaseOut)

    fun <T> easeInOut(
        seconds: Double,
        delaySeconds: Double = 0.0,
        reduceMotion: Boolean = false,
    ): FiniteAnimationSpec<T> =
        if (reduceMotion) reducedFadeSpec(delaySeconds)
        else tween(durationMillis = millis(seconds), delayMillis = millis(delaySeconds), easing = EaseInOut)

    fun millis(seconds: Double): Int = (seconds * 1000.0).roundToInt()
}

internal fun <T> delayed(spec: FiniteAnimationSpec<T>, delaySeconds: Double): FiniteAnimationSpec<T> =
    DelayedSpec(spec, (delaySeconds * 1_000_000_000L).toLong())

private class DelayedSpec<T>(
    private val base: FiniteAnimationSpec<T>,
    private val delayNanos: Long,
) : FiniteAnimationSpec<T> {
    override fun <V : AnimationVector> vectorize(converter: TwoWayConverter<T, V>): VectorizedFiniteAnimationSpec<V> =
        DelayedVectorizedSpec(base.vectorize(converter), delayNanos)

    override fun equals(other: Any?) =
        other is DelayedSpec<*> && other.base == base && other.delayNanos == delayNanos

    override fun hashCode() = base.hashCode() * 31 + delayNanos.hashCode()
}

private class DelayedVectorizedSpec<V : AnimationVector>(
    private val base: VectorizedFiniteAnimationSpec<V>,
    private val delayNanos: Long,
) : VectorizedFiniteAnimationSpec<V> {
    override fun getValueFromNanos(
        playTimeNanos: Long,
        initialValue: V,
        targetValue: V,
        initialVelocity: V,
    ): V = if (playTimeNanos < delayNanos) initialValue
    else base.getValueFromNanos(playTimeNanos - delayNanos, initialValue, targetValue, initialVelocity)

    override fun getVelocityFromNanos(
        playTimeNanos: Long,
        initialValue: V,
        targetValue: V,
        initialVelocity: V,
    ): V = if (playTimeNanos < delayNanos) initialVelocity
    else base.getVelocityFromNanos(playTimeNanos - delayNanos, initialValue, targetValue, initialVelocity)

    override fun getDurationNanos(initialValue: V, targetValue: V, initialVelocity: V): Long =
        delayNanos + base.getDurationNanos(initialValue, targetValue, initialVelocity)
}
