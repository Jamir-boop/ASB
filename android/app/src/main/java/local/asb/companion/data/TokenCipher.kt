package local.asb.companion.data

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

interface TokenCipher {
    fun encrypt(token: String): String
    fun decrypt(value: String): String
    fun delete()
}

internal class AndroidTokenCipher : TokenCipher {
    private companion object {
        const val PROVIDER = "AndroidKeyStore"
        const val ALIAS = "asb-token-v1"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val IV_BYTES = 12
        const val TAG_BITS = 128
    }

    private fun keyStore() = KeyStore.getInstance(PROVIDER).apply { load(null) }

    override fun encrypt(token: String): String {
        val key = keyStore().getKey(ALIAS, null) as? SecretKey
            ?: KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER).run {
                init(KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build())
                generateKey()
            }
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        check(cipher.iv.size == IV_BYTES)
        return Base64.getEncoder().encodeToString(cipher.iv + cipher.doFinal(token.toByteArray(Charsets.UTF_8)))
    }

    override fun decrypt(value: String): String {
        val data = Base64.getDecoder().decode(value)
        require(data.size > IV_BYTES + TAG_BITS / 8)
        val key = checkNotNull(keyStore().getKey(ALIAS, null))
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, data, 0, IV_BYTES))
        return cipher.doFinal(data, IV_BYTES, data.size - IV_BYTES).toString(Charsets.UTF_8)
    }

    override fun delete() = keyStore().deleteEntry(ALIAS)
}
