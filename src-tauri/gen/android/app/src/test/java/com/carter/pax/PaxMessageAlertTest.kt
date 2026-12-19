package com.carter.pax

import org.junit.Assert.assertEquals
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

    @Test
    fun duplicateAlertsForAlreadyNotifiedEventsAreSuppressed() {
        val alerted = setOf("!room:example.org" to "\$ev1")
        assertTrue(shouldSuppressDuplicateAlert("!room:example.org", "\$ev1", missedCall = false, silent = false, recentlyAlerted = alerted))
        assertTrue(shouldSuppressDuplicateAlert("!room:example.org", "\$ev1", missedCall = false, silent = true, recentlyAlerted = alerted))
        assertFalse(shouldSuppressDuplicateAlert("!room:example.org", "\$ev2", missedCall = false, silent = false, recentlyAlerted = alerted))
        assertFalse(shouldSuppressDuplicateAlert("!room:example.org", "", missedCall = false, silent = false, recentlyAlerted = alerted))
        assertFalse(shouldSuppressDuplicateAlert("!room:example.org", "\$ev1", missedCall = true, silent = false, recentlyAlerted = alerted))
    }

    @Test
    fun roomAlertEntriesGroupPerRoomUpgradeSilentAndPruneOnCrossDeviceRead() {
        val first = RoomAlertEntry("\$ev1", "Sam", "New message", timestamp = 100L, silent = true)
        val merged1 = mergeRoomAlertEntry(emptyList(), first, maxEntries = 3)
        assertTrue(merged1.changed)
        assertFalse(merged1.shouldAlertLoudly)
        assertEquals(listOf(first), merged1.entries)

        // Upgrading the same silent event alerts loudly once and replaces in place.
        val resolved = RoomAlertEntry("\$ev1", "Sam", "Hello!", timestamp = 120L, silent = false)
        val merged2 = mergeRoomAlertEntry(merged1.entries, resolved, maxEntries = 3)
        assertTrue(merged2.changed)
        assertTrue(merged2.shouldAlertLoudly)
        assertEquals(1, merged2.entries.size)
        assertEquals("Hello!", merged2.entries[0].body)
        assertEquals(100L, merged2.entries[0].timestamp)

        // A late silent retry must not downgrade the resolved entry.
        val downgrade = mergeRoomAlertEntry(merged2.entries, first, maxEntries = 3)
        assertFalse(downgrade.changed)
        assertFalse(downgrade.shouldAlertLoudly)

        // Additional messages append to the same room notification up to maxEntries.
        val second = RoomAlertEntry("\$ev2", "Sam", "Are you there?", timestamp = 200L, silent = false)
        val merged3 = mergeRoomAlertEntry(merged2.entries, second, maxEntries = 3)
        assertEquals(listOf("\$ev1", "\$ev2"), merged3.entries.map { it.eventId })

        // Cross-device read as of 150ms clears $ev1 (100ms) while preserving $ev2 (200ms).
        val afterCrossDeviceRead = pruneEntriesBefore(merged3.entries, beforeTimestampMs = 150L)
        assertEquals(listOf("\$ev2"), afterCrossDeviceRead.map { it.eventId })

        // Reading at 250ms clears the room completely.
        assertTrue(pruneEntriesBefore(merged3.entries, beforeTimestampMs = 250L).isEmpty())

        // Partial read clears only covered events.
        val afterPartialRead = pruneReadEntries(merged3.entries, "!dm:example.org", "!dm:example.org", setOf("\$ev1"), 0L)
        assertEquals(listOf("\$ev2"), afterPartialRead.map { it.eventId })
    }
}
