package local.asb.companion

import java.net.InetAddress
import local.asb.companion.data.Endpoint
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.sha256Hex
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate

/** Shared TLS MockWebServer fixture for API and Robolectric UI tests. */
internal class TlsTestServer(
    val server: MockWebServer,
    val fingerprint: String,
    val tls: HandshakeCertificates,
) {
    val port: Int get() = server.port

    fun api(token: String = "t".repeat(43), pin: String = fingerprint, host: String = "127.0.0.1", onNotPaired: () -> Unit = {}): AsbApi =
        AsbApi(MemoryPaths(listOf(Endpoint("lan", host))), server.port, pin, token, onNotPaired = onNotPaired)

    fun shutdown() = server.shutdown()

    companion object {
        fun start(commonName: String = "ASB test", configure: MockWebServer.() -> Unit = {}): TlsTestServer {
            val certificate = HeldCertificate.Builder().commonName(commonName).ecdsa256().build()
            val fingerprint = sha256Hex(certificate.certificate.encoded)
            val tls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
            val server = MockWebServer().apply {
                useHttps(tls.sslSocketFactory(), false)
                configure()
                start(InetAddress.getByName("127.0.0.1"), 0)
            }
            return TlsTestServer(server, fingerprint, tls)
        }
    }
}
