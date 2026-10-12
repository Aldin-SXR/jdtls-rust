package com.jdtls.ecjbridge;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Map;
import java.util.zip.ZipFile;

import org.eclipse.jdt.core.search.SearchDocument;
import org.eclipse.jdt.internal.core.index.DiskIndex;
import org.eclipse.jdt.internal.core.index.FileIndexLocation;
import org.eclipse.jdt.internal.core.index.Index;
import org.eclipse.jdt.internal.core.search.indexing.BinaryIndexer;

/** Native binary-index serialization. Rust chooses libraries, freshness and publication. */
final class LibraryIndexService {
    static Map<String, Object> info(String library, String file) throws IOException {
        if (file == null) return Map.of("version", DiskIndex.INDEX_VERSION);
        var index = new Index(new FileIndexLocation(Path.of(file).toFile()), library, true);
        String[] documents = index.queryDocumentNames(null);
        return Map.of("version", DiskIndex.INDEX_VERSION,
                "documents", documents == null ? 0 : documents.length);
    }

    static Map<String, Object> write(String library, String file) throws IOException {
        var index = new Index(new FileIndexLocation(Path.of(file).toFile()), library, false);
        index.reset();
        int count = 0;
        if (RuntimeImage.isImage(library)) {
            var image = RuntimeImage.open(library);
            Path modules = image.getPath("/modules");
            try (var paths = Files.walk(modules)) {
                var classes = paths.filter(path -> path.toString().endsWith(".class")).iterator();
                while (classes.hasNext()) {
                    Path path = classes.next();
                    add(index, modules.relativize(path).toString(), Files.readAllBytes(path));
                    if (++count % 1000 == 0) index.save();
                }
            }
        } else {
            try (var zip = new ZipFile(library)) {
                var entries = zip.entries();
                while (entries.hasMoreElements()) {
                    var entry = entries.nextElement();
                    if (entry.isDirectory() || !entry.getName().endsWith(".class")) continue;
                    try (var input = zip.getInputStream(entry)) {
                        add(index, entry.getName(), input.readAllBytes());
                    }
                    if (++count % 1000 == 0) index.save();
                }
            }
        }
        index.save();
        // Opening the saved native format also verifies its header and document table.
        return info(library, file);
    }

    private static void add(Index index, String path, byte[] bytes) {
        var document = new SearchDocument(path, null) {
            @Override public byte[] getByteContents() { return bytes; }
            @Override public char[] getCharContents() { return null; }
            @Override public String getEncoding() { return null; }
            @Override public void removeAllIndexEntries() { index.remove(getPath()); }
            @Override public void addIndexEntry(char[] category, char[] key) {
                index.addIndexEntry(category, key, getPath());
            }
        };
        new BinaryIndexer(document).indexDocument();
    }
}
