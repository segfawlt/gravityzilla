// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.motion

import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.tween
import kotlin.math.PI
import kotlin.math.max
import kotlin.math.min

enum class MotionPhase { Enter, Exit }

sealed interface MotionCurve {
    val duration: Double
    val bounce: Double get() = 0.0

    val springParameters: SpringSolver.Parameters get() = SpringSolver.parameters(duration, bounce)

    data class Spring(override val duration: Double, override val bounce: Double) : MotionCurve
    data class EaseOut(override val duration: Double) : MotionCurve
    data class EaseInOut(override val duration: Double) : MotionCurve

    fun <T> animation(visibilityThreshold: T? = null): FiniteAnimationSpec<T> = when (this) {
        is Spring -> MotionSpring(duration, bounce).spec(visibilityThreshold)
        is EaseOut -> tween(durationMillis = Motion.millis(duration), easing = Motion.EaseOut)
        is EaseInOut -> tween(durationMillis = Motion.millis(duration), easing = Motion.EaseInOut)
    }
}

/**
 * The fourteen OpenCode motion roles. Under Reduce Motion every role collapses to [Reduced].
 */
enum class MotionRole {
    Press,
    MicroIn,
    MicroOut,
    Swap,
    Layout,
    Collapse,
    PanelOpen,
    PanelClose,
    Surface,
    Release,
    Flight,
    Keyboard,
    Dim,
    Reduced;

    fun curve(phase: MotionPhase = MotionPhase.Enter, reduceMotion: Boolean = false): MotionCurve {
        if (reduceMotion) return Reduced.curve()
        val enter = phase == MotionPhase.Enter
        return when (this) {
            Press -> if (enter) MotionCurve.EaseOut(MotionTunables.PRESS_DURATION) else springOf(MotionTunables.microInSpring)
            MicroIn -> springOf(if (enter) MotionTunables.microInSpring else MotionTunables.microOutSpring)
            MicroOut -> springOf(MotionTunables.microOutSpring)
            Swap -> MotionCurve.EaseOut(if (enter) MotionTunables.SWAP_IN_DURATION else MotionTunables.SWAP_OUT_DURATION)
            Layout -> springOf(if (enter) MotionTunables.layoutSpring else MotionTunables.collapseSpring)
            Collapse -> springOf(MotionTunables.collapseSpring)
            PanelOpen -> springOf(if (enter) MotionTunables.panelOpenSpring else MotionTunables.panelCloseSpring)
            PanelClose -> springOf(MotionTunables.panelCloseSpring)
            Surface -> springOf(MotionTunables.surfaceSpring)
            Flight -> springOf(MotionTunables.flightSpring)
            Release -> MotionCurve.Spring(2 * PI / max(MotionTunables.RELEASE_OMEGA, 0.01), 0.0)
            Keyboard -> MotionCurve.Spring(MotionTunables.KEYBOARD_DURATION, 0.0)
            Dim -> MotionCurve.EaseOut(MotionTunables.DIM_DURATION)
            Reduced -> MotionCurve.EaseInOut(MotionTunables.REDUCED_DURATION)
        }
    }

    val spring: MotionSpring
        get() {
            val curve = curve()
            return MotionSpring(curve.duration, curve.bounce)
        }

    fun <T> animation(
        phase: MotionPhase = MotionPhase.Enter,
        reduceMotion: Boolean = false,
        delaySeconds: Double = 0.0,
        visibilityThreshold: T? = null,
    ): FiniteAnimationSpec<T> {
        val base = curve(phase, reduceMotion).animation(visibilityThreshold)
        if (reduceMotion || delaySeconds <= 0.0) return base
        return delayed(base, delaySeconds)
    }

    fun <T> staggered(
        index: Int,
        phase: MotionPhase = MotionPhase.Enter,
        reduceMotion: Boolean = false,
        visibilityThreshold: T? = null,
    ): FiniteAnimationSpec<T> = animation(phase, reduceMotion, staggerDelay(index), visibilityThreshold)

    fun initialVelocity(velocity: Float, reduceMotion: Boolean): Float = if (reduceMotion) 0f else velocity

    companion object {
        fun staggerDelay(index: Int): Double =
            min(max(index, 0) * MotionTunables.STAGGER_STEP, MotionTunables.STAGGER_CAP)

        private fun springOf(spring: MotionSpring): MotionCurve = MotionCurve.Spring(spring.duration, spring.bounce)
    }
}

fun SpringSolver(
    role: MotionRole,
    phase: MotionPhase = MotionPhase.Enter,
    value: Double,
    velocity: Double = 0.0,
    target: Double,
    reduceMotion: Boolean = false,
    positionEpsilon: Double = 0.25,
    velocityEpsilon: Double = 4.0,
): SpringSolver {
    val parameters = role.curve(phase, reduceMotion).springParameters
    return SpringSolver(
        value = value,
        velocity = if (reduceMotion) 0.0 else velocity,
        target = target,
        omega = parameters.omega,
        zeta = parameters.zeta,
        positionEpsilon = positionEpsilon,
        velocityEpsilon = velocityEpsilon,
    )
}

fun SpringSolver.retarget(
    newTarget: Double,
    role: MotionRole,
    phase: MotionPhase = MotionPhase.Enter,
    preservingVelocity: Double? = null,
    reduceMotion: Boolean = false,
) {
    val curve = role.curve(phase, reduceMotion)
    retarget(newTarget, preservingVelocity = preservingVelocity, duration = curve.duration, bounce = curve.bounce)
    if (reduceMotion) velocity = 0.0
}
