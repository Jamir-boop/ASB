package local.asb.companion

import org.junit.Assert.assertEquals
import org.junit.Test

class StartScreenTest {
    @Test fun onlyAnActivePairingWithASavedEndpointSkipsVerification() {
        assertEquals(Screen.SESSIONS, startScreen(hasEndpoint = true, revoked = false))
        assertEquals(Screen.VERIFY, startScreen(hasEndpoint = false, revoked = false))
        assertEquals(Screen.VERIFY, startScreen(hasEndpoint = true, revoked = true))
    }
}
