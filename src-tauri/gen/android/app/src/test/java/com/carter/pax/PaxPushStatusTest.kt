package com.carter.pax

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PaxPushStatusTest {
    @Test
    fun confirmedRegistrationStaysRemoteAvailableWhenTokenMatches() {
        val stored = StoredPushStatus(
            state = "registered",
            remoteAvailable = true,
            retrying = false,
            confirmedAtMs = 1_000L,
            retryAfterMs = null,
            error = null,
            confirmedToken = "token-a",
        )
        val snapshot = effectivePushSnapshot(stored, currentToken = "token-a")
        assertEquals("registered", snapshot.state)
        assertTrue(snapshot.remoteAvailable)
        assertFalse(snapshot.retrying)
        assertEquals(1_000L, snapshot.confirmedAtMs)
    }

    @Test
    fun rotatedTokenInvalidatesRemoteAvailabilityUntilReconfirmed() {
        val stored = StoredPushStatus(
            state = "registered",
            remoteAvailable = true,
            retrying = false,
            confirmedAtMs = 1_000L,
            retryAfterMs = null,
            error = null,
            confirmedToken = "token-old",
        )
        val snapshot = effectivePushSnapshot(stored, currentToken = "token-new")
        assertEquals("pending", snapshot.state)
        assertFalse(snapshot.remoteAvailable)
        assertTrue(snapshot.retrying)
        assertNull(snapshot.error)
    }

    @Test
    fun failedAndRetryingStatesReportRemoteUnavailable() {
        val stored = StoredPushStatus(
            state = "retrying",
            remoteAvailable = false,
            retrying = true,
            confirmedAtMs = null,
            retryAfterMs = 5_000L,
            error = "Gateway down",
            confirmedToken = null,
        )
        val snapshot = effectivePushSnapshot(stored, currentToken = "token-a")
        assertEquals("retrying", snapshot.state)
        assertFalse(snapshot.remoteAvailable)
        assertTrue(snapshot.retrying)
        assertEquals(5_000L, snapshot.retryAfterMs)
        assertEquals("Gateway down", snapshot.error)
    }
}
