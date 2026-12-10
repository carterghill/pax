package com.carter.pax

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PaxMessageAlertTest {
    @Test
    fun readingTheLatestPageClearsOnlyCoveredAlertsInThatRoom() {
        val events = setOf("opened")
        assertTrue(isReadAlert("room", events, 100, "room", "older", 90))
        assertTrue(isReadAlert("room", events, 100, "room", "opened", 110))
        assertFalse(isReadAlert("room", events, 100, "room", "new", 110))
        assertFalse(isReadAlert("room", events, 100, "other-room", "older", 90))
        assertTrue(isReadAlert("room", events, 100, null, "opened", 90))
        assertFalse(isReadAlert("room", events, 100, null, "other-alert", 90))
    }

    @Test
    fun openingHistoryKeepsNewerAlertsEvenWhenTheyWerePostedEarlier() {
        val events = setOf("opened")
        assertFalse(isReadAlert("room", events, 0, "room", "newer", 20))
        assertTrue(isReadAlert("room", events, 0, "room", "opened", 30))
    }

    @Test
    fun confirmedMessagesCanPopUpWithoutAMatrixSoundTweak() {
        for (type in listOf("m.room.message", "m.room.encrypted", null)) {
            assertFalse(shouldPostSilently(type, "message", soundRequested = false))
        }
    }

    @Test
    fun roomFormattingDoesNotChangeDelivery() {
        for (kind in listOf("room", null)) {
            assertFalse(shouldPostSilently("m.room.message", kind, soundRequested = false))
            assertTrue(shouldPostSilently("m.room.encrypted", kind, soundRequested = false))
            assertTrue(shouldPostSilently(null, kind, soundRequested = false))
        }
    }

    @Test
    fun otherResolvedEventsKeepTheirPushRuleBehavior() {
        assertTrue(shouldPostSilently("m.room.encrypted", "event", soundRequested = false))
        assertFalse(shouldPostSilently("m.room.encrypted", "event", soundRequested = true))
    }
}
