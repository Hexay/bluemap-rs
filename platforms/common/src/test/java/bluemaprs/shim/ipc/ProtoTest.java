package bluemaprs.shim.ipc;

import bluemaprs.shim.ipc.Proto.ReadyInfo;
import com.google.gson.JsonParser;
import org.junit.jupiter.api.Test;

import java.io.IOException;

import static java.nio.charset.StandardCharsets.UTF_8;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

class ProtoTest {

    private static ReadyInfo ready(int... markerBytes) {
        StringBuilder maps = new StringBuilder();
        for (int i = 0; i < markerBytes.length; i++) {
            if (i > 0) maps.append(',');
            maps.append("{\"id\":\"m").append(i).append("\",\"configMarkersBytes\":").append(markerBytes[i]).append('}');
        }
        return Msg.parse(JsonParser.parseString("{\"t\":\"Ready\",\"maps\":[" + maps + "]}").getAsJsonObject(),
                ReadyInfo.class);
    }

    @Test
    void configMarkersAreCutFromTheBodyInMapOrder() throws IOException {
        String a = "{\"s\":{\"label\":\"ü\"}}", b = "{}";
        byte[] body = (a + b).getBytes(UTF_8);
        ReadyInfo filled = ready(a.getBytes(UTF_8).length, 0, 2).withConfigMarkers(body);
        assertEquals(a, filled.maps().get(0).configMarkers());
        assertEquals("", filled.maps().get(1).configMarkers());
        assertEquals(b, filled.maps().get(2).configMarkers());
    }

    @Test
    void lengthsBeyondTheBodyAreRejected() {
        assertThrows(IOException.class, () -> ready(3, 2).withConfigMarkers("{}{".getBytes(UTF_8)));
        assertThrows(IOException.class, () -> ready(-1).withConfigMarkers(new byte[0]));
    }

}
