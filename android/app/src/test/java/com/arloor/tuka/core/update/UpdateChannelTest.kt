package com.arloor.tuka.core.update

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdateChannelTest {
    @Test fun savedPreferenceWinsAcrossPromotionAndOptOut() {
        assertEquals(UpdateChannel.Stable, UpdateChannel.initial(null, "0.1.56"))
        assertEquals(UpdateChannel.Alpha, UpdateChannel.initial(null, "0.1.57-alpha.1"))
        assertEquals(UpdateChannel.Alpha, UpdateChannel.initial("alpha", "0.1.57"))
        assertEquals(UpdateChannel.Stable, UpdateChannel.initial("stable", "0.1.57-alpha.1"))
    }

    @Test fun acceptsOnlyExpectedTargetsAndLegacyStable() {
        for (channel in UpdateChannel.entries) {
            assertTrue(channel.accepts("0.1.57", null))
            assertTrue(channel.accepts("0.1.57", "stable"))
            assertFalse(channel.accepts("0.1.57", "alpha"))
            assertFalse(channel.accepts("0.1.57-alpha.1", "stable"))
            assertFalse(channel.accepts("0.1.57-beta.1", null))
            assertFalse(channel.accepts("0.1.57-alpha.01", "alpha"))
        }
        assertTrue(UpdateChannel.Alpha.accepts("0.1.57-alpha.10", "alpha"))
        assertFalse(UpdateChannel.Stable.accepts("0.1.57-alpha.10", "alpha"))
    }
}
