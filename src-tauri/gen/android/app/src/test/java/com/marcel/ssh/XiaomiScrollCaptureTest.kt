package com.marcel.ssh

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class XiaomiScrollCaptureTest {
    @Test
    fun ordinaryScreenshotThenFocusedFingerSwipeIsNotCapture() {
        assertFalse(XiaomiScrollCapture.isCaptureDrag(
            recentScreenshot = true, focused = true, unknownTool = false,
        ) { false })
    }

    @Test
    fun syntheticInputAloneDoesNotStartCapture() {
        for (focused in listOf(false, true)) {
            for (unknownTool in listOf(false, true)) {
                assertFalse(XiaomiScrollCapture.isCaptureDrag(
                    recentScreenshot = false, focused = focused, unknownTool = unknownTool,
                ) { false })
            }
        }
    }

    @Test
    fun recognisesSystemDispatcherWithoutScreenshotBroadcast() {
        assertTrue(XiaomiScrollCapture.isCaptureDrag(
            recentScreenshot = false, focused = true, unknownTool = true,
        ) { true })
    }

    @Test
    fun recognisesScreenshotFollowedBySystemDragWithoutInspectingStack() {
        assertTrue(XiaomiScrollCapture.isCaptureDrag(
            recentScreenshot = true, focused = false, unknownTool = false,
        ) { error("unexpected stack lookup") })
        assertTrue(XiaomiScrollCapture.isCaptureDrag(
            recentScreenshot = true, focused = true, unknownTool = true,
        ) { error("unexpected stack lookup") })
    }
}
