package com.jdtls.ecjbridge;

import java.util.HashSet;
import java.util.Set;
import org.eclipse.jdt.core.search.SearchDocument;
import org.eclipse.jdt.internal.core.search.indexing.BinaryIndexer;

/** The reference names emitted by JDT's class-file indexer. */
final class BinaryIndexFacts {
    private BinaryIndexFacts() {}

    static Set<String> typeReferences(byte[] bytes) {
        Set<String> names = new HashSet<>();
        SearchDocument document = new SearchDocument("binary.class", null) {
            @Override public byte[] getByteContents() { return bytes; }
            @Override public char[] getCharContents() { return null; }
            @Override public String getEncoding() { return null; }
            @Override public void removeAllIndexEntries() {}
            @Override public void addIndexEntry(char[] category, char[] key) {
                String name = new String(category);
                if (name.equals("ref") || name.equals("annotationRef")) names.add(new String(key));
            }
        };
        new BinaryIndexer(document).indexDocument();
        return names;
    }
}
