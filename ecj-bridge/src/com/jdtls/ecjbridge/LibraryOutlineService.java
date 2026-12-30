package com.jdtls.ecjbridge;

import com.google.gson.JsonObject;
import com.jdtls.ecjbridge.ClassFileService.ClassFileDesc;
import org.eclipse.jdt.core.Signature;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFileConstants;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFileReader;
import org.eclipse.jdt.internal.compiler.classfmt.ClassFormatException;

import java.util.*;

/**
 * The members of library types as the Java model lists them (fields, methods,
 * then member types, in class-file order), with the types they extend, for
 * every type reachable from the requested ones.
 */
final class LibraryOutlineService {
    private LibraryOutlineService() {}

    static Object types(List<String> classpath, JsonObject query) {
        Map<String, String> attachments = new HashMap<>();
        if (query.has("sourceAttachments")) query.getAsJsonObject("sourceAttachments").entrySet()
                .forEach(e -> attachments.put(e.getKey(), e.getValue().getAsString()));
        Map<String, Object> types = new LinkedHashMap<>();
        Map<String, String> sources = new LinkedHashMap<>();
        Deque<String> work = new ArrayDeque<>();
        query.getAsJsonArray("names").forEach(name -> work.add(name.getAsString()));
        Set<String> seen = new HashSet<>(work);
        while (!work.isEmpty()) {
            String name = work.poll();
            ClassFileDesc desc = ClassFileService.locate(classpath, name);
            byte[] bytes = desc == null ? null : ClassFileService.bytes(desc);
            if (bytes == null) continue;
            Map<String, Object> type;
            try {
                type = type(new ClassFileReader(bytes, null), name);
            } catch (ClassFormatException unreadable) {
                continue;
            }
            type.put("classFile", desc);
            String top = name.contains("$") ? name.substring(0, name.indexOf('$')) : name;
            type.put("source", top);
            if (!sources.containsKey(top)) sources.put(top, ClassFileService.attachedSource(desc, attachments));
            types.put(name, type);
            List<String> next = new ArrayList<>();
            if (type.get("superclass") instanceof String superclass) next.add(superclass);
            for (Object s : (List<?>) type.get("interfaces")) next.add((String) s);
            for (Object s : (List<?>) type.get("types")) next.add((String) s);
            for (String s : next) if (!s.equals("java.lang.Object") && seen.add(s)) work.add(s);
        }
        sources.values().removeIf(Objects::isNull);
        return Map.of("types", types, "sources", sources);
    }

    private static Map<String, Object> type(ClassFileReader reader, String name) {
        Map<String, Object> out = new LinkedHashMap<>();
        String simple = name.substring(Math.max(name.lastIndexOf('.'), name.lastIndexOf('$')) + 1);
        int flags = reader.getModifiers();
        out.put("name", simple);
        out.put("typeParameters", typeParameters(reader.getGenericSignature(), true));
        out.put("flags", flags & 0xffff);
        out.put("deprecated", (flags & ClassFileConstants.AccDeprecated) != 0);
        if (reader.getSuperclassName() != null) out.put("superclass", dotted(reader.getSuperclassName()));
        List<String> interfaces = new ArrayList<>();
        if (reader.getInterfaceNames() != null) for (char[] i : reader.getInterfaceNames()) interfaces.add(dotted(i));
        out.put("interfaces", interfaces);
        List<Object> members = new ArrayList<>();
        if (reader.getFields() != null) for (var field : reader.getFields()) {
            int modifiers = field.getModifiers();
            if ((modifiers & ClassFileConstants.AccSynthetic) != 0) continue;
            members.add(member(new String(field.getName()), false, false, modifiers, List.of(), List.of()));
        }
        if (reader.getMethods() != null) for (var method : reader.getMethods()) {
            int modifiers = method.getModifiers();
            if ((modifiers & ClassFileConstants.AccSynthetic) != 0 || method.isClinit()) continue;
            char[] signature = method.getGenericSignature();
            if (signature == null) signature = method.getMethodDescriptor();
            List<String> parameters = new ArrayList<>();
            for (char[] parameter : Signature.getParameterTypes(signature)) parameters.add(label(modelFormat(parameter)));
            if ((modifiers & ClassFileConstants.AccVarargs) != 0 && !parameters.isEmpty()) {
                String last = parameters.removeLast();
                parameters.add(last.endsWith("[]") ? last.substring(0, last.length() - 2) + "..." : last);
            }
            members.add(member(method.isConstructor() ? simple : new String(method.getSelector()), true, method.isConstructor(),
                    modifiers, parameters, typeParameters(method.getGenericSignature(), false)));
        }
        out.put("members", members);
        List<String> types = new ArrayList<>();
        if (reader.getMemberTypes() != null) for (var nested : reader.getMemberTypes()) {
            if ((nested.getModifiers() & ClassFileConstants.AccSynthetic) == 0) types.add(dotted(nested.getName()));
        }
        out.put("types", types);
        return out;
    }

    private static Map<String, Object> member(String name, boolean method, boolean constructor, int flags,
            List<String> parameters, List<String> typeParameters) {
        Map<String, Object> out = new LinkedHashMap<>();
        out.put("name", name);
        out.put("method", method);
        out.put("constructor", constructor);
        out.put("flags", flags & 0xffff);
        out.put("deprecated", (flags & ClassFileConstants.AccDeprecated) != 0);
        out.put("parameters", parameters);
        out.put("typeParameters", typeParameters);
        return out;
    }

    private static String dotted(char[] name) {
        return new String(name).replace('/', '.');
    }

    private static String modelFormat(char[] signature) {
        return new String(signature).replace('/', '.').replace('$', '.');
    }

    private static List<String> typeParameters(char[] signature, boolean type) {
        if (signature == null || signature.length == 0 || signature[0] != '<') return List.of();
        // Signature reads the type parameters of a method: complete a class signature to one.
        String text = modelFormat(signature);
        if (type) {
            int depth = 0, end = 0;
            do {
                char c = text.charAt(end++);
                if (c == '<') depth++;
                else if (c == '>') depth--;
            } while (depth > 0);
            text = text.substring(0, end) + "()V";
        }
        List<String> out = new ArrayList<>();
        for (String parameter : Signature.getTypeParameters(text)) {
            List<String> bounds = new ArrayList<>();
            for (String bound : Signature.getTypeParameterBounds(parameter)) {
                if (!bound.isEmpty() && !bound.equals("Ljava.lang.Object;")) bounds.add(label(bound));
            }
            String name = Signature.getTypeVariable(parameter);
            out.add(bounds.isEmpty() ? name : name + " extends " + String.join(" & ", bounds));
        }
        return out;
    }

    /** {@code JavaElementLabelsCore.getTypeSignatureLabel} with simple names. */
    private static String label(String signature) {
        switch (Signature.getTypeSignatureKind(signature)) {
            case Signature.ARRAY_TYPE_SIGNATURE:
                return label(Signature.getElementType(signature)) + "[]".repeat(Signature.getArrayCount(signature));
            case Signature.CLASS_TYPE_SIGNATURE: {
                String name = Signature.getSimpleName(Signature.toString(Signature.getTypeErasure(signature)));
                String[] arguments = Signature.getTypeArguments(signature);
                if (arguments.length == 0) return name;
                List<String> labels = new ArrayList<>();
                for (String argument : arguments) labels.add(label(argument));
                return name + "<" + String.join(", ", labels) + ">";
            }
            case Signature.WILDCARD_TYPE_SIGNATURE:
                return switch (signature.charAt(0)) {
                    case Signature.C_EXTENDS -> "? extends " + label(signature.substring(1));
                    case Signature.C_SUPER -> "? super " + label(signature.substring(1));
                    default -> "?";
                };
            default:
                return Signature.toString(signature);
        }
    }
}
