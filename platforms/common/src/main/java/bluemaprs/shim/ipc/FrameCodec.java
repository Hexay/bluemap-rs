package bluemaprs.shim.ipc;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParseException;
import com.google.gson.JsonParser;

import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;

import static java.nio.charset.StandardCharsets.UTF_8;

/** {@code u32 BE frame_len = 4 + header_len + body_len | u32 BE header_len | header JSON | body}; large headers use
 * ordered internal fragments, reassembled before delivery. */
public final class FrameCodec {

    public static final int MAX_HEADER = 1 << 20;
    public static final int MAX_BODY = 64 << 20;
    public static final int MAX_LOGICAL_HEADER = 512 << 20;
    public static final int MAX_MARKER_BATCH = 256 << 20;

    private static final int FRAGMENT_CHUNK = 1 << 20;
    private static final String FRAGMENT_TYPE = "__BlueMapFragment";

    private FrameCodec() {}

    public static byte[] encode(Frame frame) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        write(out, frame);
        return out.toByteArray();
    }

    public static void write(OutputStream out, Frame frame) throws IOException {
        byte[] header = Msg.GSON.toJson(frame.header()).getBytes(UTF_8);
        byte[] body = frame.body();
        if (header.length > MAX_LOGICAL_HEADER || body.length > MAX_BODY)
            throw new IOException("frame too large: header " + header.length + " B, body " + body.length + " B");
        if (header.length <= MAX_HEADER) {
            writePhysical(out, header, body, 0, body.length);
            return;
        }

        int headerChunks = ceilDiv(header.length, FRAGMENT_CHUNK);
        int count = headerChunks + ceilDiv(body.length, FRAGMENT_CHUNK);
        for (int index = 0; index < count; index++) {
            int offset;
            int length;
            byte[] chunk;
            if (index < headerChunks) {
                offset = index * FRAGMENT_CHUNK;
                length = Math.min(FRAGMENT_CHUNK, header.length - offset);
                chunk = header;
            } else {
                offset = (index - headerChunks) * FRAGMENT_CHUNK;
                length = Math.min(FRAGMENT_CHUNK, body.length - offset);
                chunk = body;
            }
            JsonObject fragment = Msg.of(FRAGMENT_TYPE);
            fragment.addProperty("index", index);
            fragment.addProperty("count", count);
            fragment.addProperty("headerLength", header.length);
            fragment.addProperty("bodyLength", body.length);
            writePhysical(out, Msg.GSON.toJson(fragment).getBytes(UTF_8), chunk, offset, length);
        }
    }

    private static void writePhysical(OutputStream out, byte[] header, byte[] body, int offset, int length) throws IOException {
        if (header.length > MAX_HEADER || length > MAX_BODY)
            throw new IOException("frame too large: header " + header.length + " B, body " + length + " B");
        out.write(ByteBuffer.allocate(8 + header.length + length)
                .putInt(4 + header.length + length)
                .putInt(header.length)
                .put(header)
                .put(body, offset, length)
                .array());
    }

    private static int ceilDiv(int n, int divisor) {
        return (n + divisor - 1) / divisor;
    }

    private record FragmentInfo(int index, int count, int headerLength, int bodyLength) {

        static FragmentInfo parse(JsonObject header) throws IOException {
            JsonElement type = header.get("t");
            if (type == null || !type.isJsonPrimitive() || !type.getAsJsonPrimitive().isString()
                    || !FRAGMENT_TYPE.equals(type.getAsString()))
                throw new IOException("malformed fragmented frame: expected fragment frame");
            FragmentInfo info = new FragmentInfo(
                    intField(header, "index"), intField(header, "count"),
                    intField(header, "headerLength"), intField(header, "bodyLength"));
            if (info.headerLength <= MAX_HEADER || info.headerLength > MAX_LOGICAL_HEADER || info.bodyLength > MAX_BODY)
                throw new IOException("malformed fragmented frame: declared logical frame size is out of bounds");
            return info;
        }

        private static int intField(JsonObject header, String field) throws IOException {
            try {
                long value = header.get(field).getAsLong();
                if (value < 0 || value > Integer.MAX_VALUE) throw new NumberFormatException();
                return (int) value;
            } catch (RuntimeException e) {
                throw new IOException("malformed fragmented frame: invalid " + field, e);
            }
        }

        int headerChunks() {
            return ceilDiv(headerLength, FRAGMENT_CHUNK);
        }

        int expectedCount() {
            return headerChunks() + ceilDiv(bodyLength, FRAGMENT_CHUNK);
        }

        boolean sameMessage(FragmentInfo other) {
            return count == other.count && headerLength == other.headerLength && bodyLength == other.bodyLength;
        }
    }

    /** The next frame, or {@code null} on a clean EOF between frames. */
    public static Frame read(InputStream in) throws IOException {
        Frame frame = readPhysical(in);
        if (frame == null || !FRAGMENT_TYPE.equals(frame.type())) return frame;

        FragmentInfo first = FragmentInfo.parse(frame.header());
        if (first.index() != 0) throw new IOException("malformed fragmented frame: first fragment index is not zero");
        if (first.count() != first.expectedCount())
            throw new IOException("malformed fragmented frame: fragment count does not match declared lengths");

        byte[] header = new byte[first.headerLength()];
        byte[] body = new byte[first.bodyLength()];
        for (int index = 0; index < first.count(); index++) {
            Frame part = index == 0 ? frame : readPhysical(in);
            if (part == null) throw new EOFException("stream ended inside fragmented frame");
            FragmentInfo info = FragmentInfo.parse(part.header());
            if (info.index() != index || !first.sameMessage(info))
                throw new IOException("malformed fragmented frame: fragment sequence or metadata mismatch");

            byte[] target;
            int offset;
            int expectedLength;
            if (index < first.headerChunks()) {
                target = header;
                offset = index * FRAGMENT_CHUNK;
                expectedLength = Math.min(FRAGMENT_CHUNK, first.headerLength() - offset);
            } else {
                int bodyIndex = index - first.headerChunks();
                target = body;
                offset = bodyIndex * FRAGMENT_CHUNK;
                expectedLength = Math.min(FRAGMENT_CHUNK, first.bodyLength() - offset);
            }
            if (part.body().length != expectedLength)
                throw new IOException("malformed fragmented frame: fragment payload length mismatch");
            System.arraycopy(part.body(), 0, target, offset, expectedLength);
        }
        return new Frame(parseHeader(header), body);
    }

    private static Frame readPhysical(InputStream in) throws IOException {
        byte[] len = new byte[4];
        int got = 0;
        while (got < 4) {
            int n = in.read(len, got, 4 - got);
            if (n < 0) {
                if (got == 0) return null;
                throw new EOFException("stream ended inside a frame");
            }
            got += n;
        }
        long frameLen = Integer.toUnsignedLong(ByteBuffer.wrap(len).getInt());
        if (frameLen < 4) throw new IOException("malformed frame length " + frameLen);
        long headerLen = Integer.toUnsignedLong(ByteBuffer.wrap(readExactly(in, 4)).getInt());
        long rest = frameLen - 4;
        if (headerLen > rest) throw new IOException("malformed frame length " + frameLen);
        long bodyLen = rest - headerLen;
        if (headerLen > MAX_HEADER || bodyLen > MAX_BODY)
            throw new IOException("frame too large: header " + headerLen + " B, body " + bodyLen + " B");

        byte[] header = readExactly(in, (int) headerLen);
        byte[] body = bodyLen == 0 ? Frame.EMPTY : readExactly(in, (int) bodyLen);
        return new Frame(parseHeader(header), body);
    }

    private static JsonObject parseHeader(byte[] bytes) throws IOException {
        JsonElement json;
        try {
            json = JsonParser.parseString(new String(bytes, UTF_8));
        } catch (JsonParseException e) {
            throw new IOException("malformed header: " + e.getMessage(), e);
        }
        if (json instanceof JsonObject obj
                && obj.get("t") instanceof JsonElement t && t.isJsonPrimitive() && t.getAsJsonPrimitive().isString())
            return obj;
        throw new IOException("header has no string field \"t\"");
    }

    private static byte[] readExactly(InputStream in, int len) throws IOException {
        byte[] buf = in.readNBytes(len);
        if (buf.length < len) throw new EOFException("stream ended inside a frame");
        return buf;
    }

}
