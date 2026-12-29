package local.asb.companion.net

import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager
import okhttp3.ConnectionPool
import okhttp3.ConnectionSpec
import okhttp3.OkHttpClient
import okhttp3.TlsVersion

fun sha256Hex(bytes: ByteArray): String = MessageDigest.getInstance("SHA-256")
    .digest(bytes).joinToString("") { "%02x".format(it) }

/**
 * One pool for every pinned client (two idle sockets each for the screen and the live service), so a network change
 * can drop all idle sockets of the old network at once. A client uses only its own sockets: the pin is part of the address.
 * An idle socket stays 55 s: longer than the 30 s idle poll of the live service, and 10 s under the 65 s of the gateway.
 */
val pinnedConnections = ConnectionPool(4, 55, TimeUnit.SECONDS)

private val pinnedClients = ConcurrentHashMap<String, OkHttpClient>()

/**
 * One client for each pin, shared by the screen, the live service, the worker, and the receivers: OkHttp reuses a socket and a
 * TLS session only for the same client. computeIfAbsent builds it once, also when the start-up thread and the first screen ask together.
 */
fun pinnedClient(fingerprintHex: String): OkHttpClient = pinnedClients.computeIfAbsent(fingerprintHex) { buildPinnedClient(it) }

private fun buildPinnedClient(fingerprintHex: String): OkHttpClient {
    require(fingerprintHex.matches(Regex("[0-9a-f]{64}"))) { "Invalid certificate fingerprint" }
    val trust = object : X509TrustManager {
        override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) =
            throw CertificateException("Client certificates are not used")

        override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
            if (chain.isEmpty() || sha256Hex(chain[0].encoded) != fingerprintHex) {
                throw CertificateException("ASB certificate does not match the paired PC")
            }
        }

        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
    }
    val ssl = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
    return OkHttpClient.Builder()
        .sslSocketFactory(ssl.socketFactory, trust)
        .hostnameVerifier { _, session ->
            val cert = session.peerCertificates.firstOrNull() as? X509Certificate
            cert != null && sha256Hex(cert.encoded) == fingerprintHex
        }
        .connectionSpecs(listOf(ConnectionSpec.Builder(ConnectionSpec.RESTRICTED_TLS)
            .tlsVersions(TlsVersion.TLS_1_3).build()))
        .followRedirects(false)
        .followSslRedirects(false)
        .retryOnConnectionFailure(false)
        // No retry, so drop idle connections before the gateway closes them (it keeps them 65 s, the pool 55 s); AsbApi.send
        // retries a GET once when a restart of the gateway closed a pooled socket.
        .connectionPool(pinnedConnections)
        // Short, so a GET can try the next endpoint soon when one does not answer.
        .connectTimeout(3, TimeUnit.SECONDS)
        // 35 s is above the home's 25 s member call, so the home answers a member send before the phone gives up; a shorter
        // timeout here would make a slow member send look like a Failed send.
        .readTimeout(35, TimeUnit.SECONDS)
        .build()
}
