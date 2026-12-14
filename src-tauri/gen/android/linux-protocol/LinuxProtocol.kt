package com.marcel.ssh.protocol

import android.os.IBinder

// Shared wire format. A v1 transaction carries a JSON envelope plus an
// optional descriptor, never terminal data, file contents or credentials.
object LinuxProtocol {
    const val HOST = "com.marcel.ssh"
    const val PACKAGE = "com.marcel.ssh.linux"
    const val SERVICE = "com.marcel.ssh.linux.LinuxService"
    const val CONNECT = "com.marcel.ssh.linux.ConnectActivity"
    const val PERMISSION = "com.marcel.ssh.permission.LINUX"
    const val OWNER = "marcel.linux.owner"
    const val ENDPOINT = "marcel.linux.endpoint"
    const val LEASE = "marcel.linux.lease"
    const val FAILURE = "marcel.linux.failure"
    const val RELEASE = IBinder.FIRST_CALL_TRANSACTION + 2
    const val TOKEN = "com.marcel.ssh.linux.RUNTIME"
    const val TRANSACTION = IBinder.FIRST_CALL_TRANSACTION
    const val DOCUMENT_FINISHED = IBinder.FIRST_CALL_TRANSACTION + 1
    const val DOCUMENT_ACK = "documentCompletion"
    const val DOCUMENTS = "sharedDocuments"
    const val PHONE_MOUNT = "phoneMount"
    const val DOCUMENT_AUTHORITY = "$PACKAGE.documents"
    const val MIN = 1
    const val MAX = 1
    val REQUIRED = listOf("pty", "exec", "sftp")
}
