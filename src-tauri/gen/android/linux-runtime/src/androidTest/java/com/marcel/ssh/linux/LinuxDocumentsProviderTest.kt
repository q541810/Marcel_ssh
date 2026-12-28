package com.marcel.ssh.linux

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test
import java.io.File
import java.util.UUID

/** Real ContentResolver / kernel descriptors, no mocks of Android grants or files. */
class LinuxDocumentsProviderTest {
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    private val resolver = app.contentResolver
    private val authority = DocumentSharing.AUTHORITY
    private val guests = LinuxEnvironments(app)
    private val name = "SAF-" + UUID.randomUUID()
    private lateinit var id: String
    private lateinit var root: File
    private val shared get() = File(root, "root/Shared")

    private fun uri(key: String) = DocumentsContract.buildDocumentUri(authority, key)
    private fun children(parent: Uri): Map<String, Uri> {
        val address = DocumentsContract.buildChildDocumentsUri(authority, DocumentsContract.getDocumentId(parent))
        val columns = arrayOf(Document.COLUMN_DISPLAY_NAME, Document.COLUMN_DOCUMENT_ID)
        return resolver.query(address, columns, null, null, null)!!.use { cursor ->
            val result = mutableMapOf<String, Uri>()
            while (cursor.moveToNext()) result[cursor.getString(0)] = uri(cursor.getString(1))
            result
        }
    }

    private fun folder() = children(uri(id)).getValue("共享文件夹")
    private fun toggle(value: Boolean) = guests.changeSharing(id,
        JSONObject().put("action", "showDocuments").put("enabled", value))
    private fun share(path: String, label: String, mode: String) = guests.changeSharing(id,
        JSONObject().put("action", "shareFolder").put("path", path).put("name", label).put("mode", mode))

    @Test
    fun directViewIsReadOnlyPinnedAndNeverListedEvenWithoutFolderSharing() {
        toggle(false)
        val file = File(root, "root/阅读.txt").apply { writeText("原文") }
        val key = ViewFiles.prepare(app, guests.item(id), root, "/root/阅读.txt")
        try {
            assertTrue(runCatching { ViewFiles.info(key) }.isFailure)
            ViewFiles.claim(key)
            assertTrue(runCatching { ViewFiles.claim(key) }.isFailure)
            val view = ViewFiles.viewIntent(key)
            assertEquals(Intent.ACTION_VIEW, view.action)
            assertEquals(Intent.FLAG_GRANT_READ_URI_PERMISSION, view.flags)
            assertEquals("text/plain", view.type)
            val target = checkNotNull(view.data)
            assertEquals(uri(key), target)
            assertEquals(target, view.clipData?.getItemAt(0)?.uri)
            assertFalse(target.toString().contains(id))
            assertFalse(children(uri(DocumentSharing.ROOT)).containsKey(name))
            assertFalse(DocumentsContract.isChildDocument(resolver, uri(id), target))
            assertEquals(view.type, resolver.getType(target))
            resolver.query(target, null, null, null, null)!!.use {
                assertTrue(it.moveToFirst())
                assertEquals(file.name, it.getString(it.getColumnIndexOrThrow(Document.COLUMN_DISPLAY_NAME)))
                assertEquals(0, it.getInt(it.getColumnIndexOrThrow(Document.COLUMN_FLAGS)))
            }
            fun read() = resolver.openInputStream(target)!!.bufferedReader().use { it.readText() }
            assertEquals("原文", read())
            file.writeText("已更新")
            assertEquals("已更新", read())
            check(file.renameTo(File(root, "root/旧文件")))
            file.writeText("替换后不应读取")
            assertEquals("已更新", read())
            assertNull(runCatching { resolver.openOutputStream(target)?.use {} }.getOrNull())
            assertNull(runCatching { DocumentsContract.deleteDocument(resolver, target).takeIf { it } }.getOrNull())
        } finally {
            ViewFiles.release(key)
        }
        assertNull(runCatching { resolver.openInputStream(uri(key))?.use {} }.getOrNull())
        assertEquals("替换后不应读取", file.readText())
    }

    @Test
    fun directViewOfSftpUploadUsesTheVisibleNameAndPinsTheVideo() {
        // OpenSSH's non-overwriting RENAME links the upload and unlinks the temp
        // file. PRoot keeps both .l2s hops even with only one name left.
        val video = File(root, "root/clip.mp4")
        val marker = File(root, "root/.l2s..clip.mp4.marcel-upload-${UUID.randomUUID()}0001")
        val data = File(marker.path + ".0001").apply { writeText("video") }
        Os.symlink(data.path, marker.path)
        Os.symlink(marker.path, video.path)
        fun view(path: String) = ViewFiles.prepare(app, guests.item(id), root, path)

        val key = view("/root/clip.mp4")
        try {
            ViewFiles.claim(key)
            val intent = ViewFiles.viewIntent(key)
            assertEquals("video/mp4", intent.type)
            assertEquals(Intent.FLAG_GRANT_READ_URI_PERMISSION, intent.flags)
            assertEquals("clip.mp4", ViewFiles.info(key)!!.name)
            assertEquals(data.length(), ViewFiles.info(key)!!.size)
            check(video.renameTo(File(shared, "moved.mp4")))
            assertTrue(children(folder()).isEmpty())
            ViewFiles.release(view("/root/Shared/moved.mp4"))
            check(data.renameTo(File(root, "root/old")))
            data.writeText("replacement")
            val target = checkNotNull(intent.data)
            assertEquals("video", resolver.openInputStream(target)!!.bufferedReader().use { it.readText() })
            assertNull(runCatching { resolver.openOutputStream(target)?.use {} }.getOrNull())
        } finally {
            ViewFiles.release(key)
        }
        assertEquals("replacement", data.readText())
    }

    @Test
    fun directViewRejectsForgedOrSharedProotLinks() {
        val video = File(root, "root/clip.mp4")
        val marker = File(root, "root/.l2s.clip0001")
        val data = File(marker.path + ".0001")
        val other = File(root, "root/private").apply { writeText("private") }
        fun reject(path: String) {
            val result = runCatching { ViewFiles.prepare(app, guests.item(id), root, path) }
            result.getOrNull()?.let(ViewFiles::release)
            assertTrue(path, result.isFailure)
        }
        fun rejectLink(first: File, second: File) {
            Os.symlink(first.path, video.path)
            Os.symlink(second.path, first.path)
            try {
                reject("/root/clip.mp4")
            } finally {
                Os.remove(first.path)
                Os.remove(video.path)
            }
        }
        rejectLink(marker, other)
        rejectLink(marker, File(marker.path + ".0002").apply { writeText("shared") })
        Os.symlink(other.path, data.path)
        rejectLink(marker, data)
        Os.remove(data.path)
        data.writeText("data")
        Os.symlink(data.path, marker.path)
        reject("/root/${data.name}")
        reject("/root/${marker.name}")
        Os.remove(marker.path)
        Os.symlink(File(root, "root").path, File(root, "alias").path)
        for (parent in listOf("root/../root", "alias")) {
            val link = File(root, "$parent/${marker.name}")
            rejectLink(link, File(link.path + ".0001"))
        }
        for (dir in listOf(File(root, "proc"), File(root.parentFile, "${id}-other"))) {
            check(dir.mkdir())
            val shadow = File(dir, marker.name)
            val hidden = File(shadow.path + ".0001").apply { writeText("hidden") }
            try {
                rejectLink(shadow, hidden)
            } finally {
                hidden.delete()
                dir.delete()
            }
        }
    }

    @Test
    fun directViewRejectsLinksMountShadowsAndNonFiles() {
        val file = File(root, "root/a").apply { writeText("data") }
        Os.symlink(file.path, File(root, "root/link").path)
        Os.mkfifo(File(root, "root/pipe").path, 0x180)
        check(File(root, "proc").mkdir())
        File(root, "proc/shadow").writeText("hidden")
        for (path in listOf("/root/../root/a", "/root/link", "/root/pipe", "/root", "/proc/shadow")) {
            assertTrue(path, runCatching { ViewFiles.prepare(app, guests.item(id), root, path) }.isFailure)
        }
        guests.setPhoneMount(id, true)
        val mounted = File(PhoneMount.folder(app), name).apply { writeText("phone") }
        try {
            val key = ViewFiles.prepare(app, guests.item(id), root, "/mnt/phone/$name")
            try {
                ViewFiles.claim(key)
                assertEquals("phone", resolver.openInputStream(uri(key))!!.bufferedReader().use { it.readText() })
            } finally { ViewFiles.release(key) }
        } finally { mounted.delete() }
    }

    @Test
    fun phoneMountIsOptInAndNeverCoversExistingGuestData() {
        assertFalse(guests.item(id).optBoolean("phoneMounted"))
        val mount = File(root, "mnt/phone")
        check(mount.mkdirs())
        val old = File(mount, "project").apply { writeText("keep") }
        assertTrue(runCatching { guests.setPhoneMount(id, true) }.isFailure)
        assertEquals("keep", old.readText())
        check(old.delete())
        guests.setPhoneMount(id, true)
        val location = PhoneMount.folder(app)
        assertTrue(location.path.endsWith("/Android/media/${app.packageName}/Marcel"))
        assertTrue(guests.item(id).getBoolean("phoneMounted"))
        guests.phase(id, "running")
        assertTrue(runCatching { guests.setPhoneMount(id, false) }.isFailure)
        guests.phase(id, "stopped")
        guests.setPhoneMount(id, false)
        assertFalse(guests.item(id).getBoolean("phoneMounted"))
    }

    @Test
    fun virtualMountsNeverExposeTheirEmptyUnderlyingDirectories() {
        for (path in listOf("proc", "sys", "dev", "mnt/phone", "mnt/phone-project")) {
            check(File(root, path).mkdirs())
        }
        share("/", "完整文件系统", "write")
        share("/mnt/phone", "本地目录", "read")
        val top = children(uri(id)).getValue("完整文件系统")
        assertTrue(children(top).keys.intersect(setOf("proc", "dev", "sys")).isEmpty())
        val mnt = children(top).getValue("mnt")
        val old = children(mnt).getValue("phone")
        guests.setPhoneMount(id, true)
        assertFalse(children(uri(id)).containsKey("本地目录"))
        assertEquals(setOf("phone-project"), children(mnt).keys)
        assertFalse(DocumentsContract.isChildDocument(resolver, mnt, old))
        assertTrue(runCatching { share("/mnt/phone", "重新添加", "read") }.isFailure)
        assertTrue(runCatching { share("/proc", "进程", "read") }.isFailure)
        assertNull(runCatching { DocumentsContract.createDocument(resolver, old, "text/plain", "hidden") }.getOrNull())
        guests.setPhoneMount(id, false)
        assertTrue(children(uri(id)).containsKey("本地目录"))
        assertTrue(children(old).isEmpty())
    }

    @Before
    fun setUp() {
        id = guests.new(JSONObject().put("name", name))
        root = guests.root(id)
        check(File(root, "root").mkdirs())
        guests.phase(id, "stopped")
        assertFalse(children(uri(DocumentSharing.ROOT)).containsKey(name))
        toggle(true)
    }

    @Test
    fun phoneStorageCommitsFilesWithoutHardLinksOrOverwrites() {
        val folder = File(PhoneMount.folder(app), name)
        check(folder.mkdir())
        val first = File(folder, ".report.marcel-upload")
        val second = File(folder, "报告.txt")
        val base = "/mnt/phone/$name"
        try {
            first.writeText("from Linux")
            second.writeText("untouched")
            assertTrue(runCatching { PhoneMount.rename(app, "$base/${first.name}", "$base/${second.name}") }.isFailure)
            assertEquals("untouched", second.readText())
            assertEquals("from Linux", first.readText())
            check(second.delete())
            PhoneMount.rename(app, "$base/${first.name}", "$base/${second.name}")
            assertFalse(first.exists())
            assertEquals("from Linux", second.readText())
            for (invalid in listOf("/mnt/phone/../bad", "/mnt/phone2/other", "/root/Shared/file", "/mnt/phone/")) {
                assertTrue(runCatching { PhoneMount.rename(app, "$base/${second.name}", invalid) }.isFailure)
            }
        } finally {
            first.delete()
            second.delete()
            folder.delete()
        }
    }

    @After
    fun tearDown() {
        if (::root.isInitialized) {
            fun remove(item: File) {
                if (OsConstants.S_ISDIR(Os.lstat(item.path).st_mode)) item.listFiles()?.forEach(::remove)
                Os.remove(item.path)
            }
            remove(root)
            guests.remove(id)
        }
    }

    @Test
    fun stoppedGuestRoundTripAndReadOnlyGrantRotation() {
        assertEquals(uri(id), children(uri(DocumentSharing.ROOT))[name])
        val dir = folder()
        val note = DocumentsContract.createDocument(resolver, dir, "text/plain", "中文.txt")!!
        resolver.openOutputStream(note, "wt")!!.use { it.write("手机写回".toByteArray()) }
        assertEquals("手机写回", File(shared, "中文.txt").readText())
        File(shared, "中文.txt").writeText("Linux 写回")
        assertEquals("Linux 写回", resolver.openInputStream(note)!!.bufferedReader().use { it.readText() })
        assertTrue(DocumentsContract.isChildDocument(resolver, dir, note))
        InstrumentationRegistry.getInstrumentation().waitForIdleSync()
        share("/root/Shared", "共享文件夹", "read")
        val readOnly = children(folder()).getValue("中文.txt")
        assertNotEquals(note, readOnly)
        assertNull(runCatching { resolver.openOutputStream(note)?.use {} }.getOrNull())
        assertNull(runCatching { resolver.openOutputStream(readOnly)?.use {} }.getOrNull())
        assertEquals("Linux 写回", File(shared, "中文.txt").readText())
        toggle(false)
        assertFalse(children(uri(DocumentSharing.ROOT)).containsKey(name))
        toggle(true)
        assertNotEquals(folder(), dir)
        assertNull(runCatching { resolver.openInputStream(readOnly)?.use {} }.getOrNull())
        assertEquals("stopped", guests.item(id).getString("phase"))
    }

    @Test
    fun noLinksSpecialFilesOrPathTraversal() {
        val dir = folder()
        val secret = File(root, "private").apply { writeText("private") }
        Os.symlink(secret.path, File(shared, "link").path)
        // Android's app SELinux domain can reject link(2) itself.
        try { Os.link(secret.path, File(shared, "hard").path) }
        catch (e: android.system.ErrnoException) {
            if (e.errno != OsConstants.EACCES && e.errno != OsConstants.EPERM) throw e
        }
        Os.symlink(root.path, File(shared, "outside").path)
        Os.mkfifo(File(shared, "fifo").path, 0x180)
        assertTrue(children(dir).isEmpty())
        assertTrue(runCatching { share("/root/Shared/outside", "escape", "write") }.isFailure)
        assertTrue(runCatching { share("/root/../root", "escape", "write") }.isFailure)
        val attack = runCatching { DocumentsContract.createDocument(resolver, dir, "text/plain", "../../escaped") }
        assertNull(attack.getOrNull())
        assertFalse(File(root, "escaped").exists())
        val project = File(shared, "safe").apply { mkdir() }
        val item = File(project, "private").apply { writeText("ok") }
        val safe = children(dir).getValue("safe")
        val granted = children(safe).getValue("private")
        item.delete()
        project.delete()
        Os.symlink(root.path, project.path)
        assertNull(runCatching { resolver.openOutputStream(granted)?.use {} }.getOrNull())
        assertEquals("private", secret.readText())
    }

    @Test
    fun overlappingGrantsStayIndependentAndRenameNeverOverwrites() {
        val nested = File(shared, "project").apply { mkdir() }
        val file = File(nested, "build.sh").apply { writeText("data") }
        File(nested, "used.sh").writeText("keep")
        Os.chmod(file.path, 0x1c0)
        share("/root/Shared/project", "Project", "read")
        val parent = children(folder()).getValue("project")
        val readOnly = children(uri(id)).getValue("Project")
        val original = children(parent).getValue("build.sh")
        assertFalse(DocumentsContract.isChildDocument(resolver, readOnly, original))
        assertNull(runCatching { DocumentsContract.renameDocument(resolver, original, "used.sh") }.getOrNull())
        assertEquals("keep", File(nested, "used.sh").readText())
        val renamed = DocumentsContract.renameDocument(resolver, original, "new.sh")!!
        assertEquals(0x1c0, Os.stat(File(nested, "new.sh").path).st_mode and 0x1ff)
        assertTrue(DocumentsContract.deleteDocument(resolver, renamed))
        assertFalse(File(nested, "new.sh").exists())
    }

    @Test
    fun editingAndBackupExcludeOneAnotherAndQueriesDoNotRepairRunningState() {
        val file = DocumentsContract.createDocument(resolver, folder(), "text/plain", "sample")!!
        resolver.openFileDescriptor(file, "rw")!!.use {
            assertTrue(runCatching { DocumentSharing.checkIdle(id) }.isFailure)
        }
        InstrumentationRegistry.getInstrumentation().waitForIdleSync()
        DocumentSharing.checkIdle(id)
        guests.phase(id, "backingUp")
        assertNull(runCatching { resolver.openOutputStream(file)?.use {} }.getOrNull())
        resolver.openInputStream(file)!!.use { assertEquals(-1, it.read()) }
        guests.phase(id, "running")
        children(folder())
        val raw = app.getSharedPreferences(DataSourceId.REGISTRY.key, Context.MODE_PRIVATE).getString("items", "")!!
        assertTrue(raw.contains("\"phase\":\"running\""))
        guests.phase(id, "deleting")
        assertTrue(DocumentSharing.index(app).none { it.id == id })
    }
}
