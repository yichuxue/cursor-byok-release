import { mount, Text, View } from "nsh";
import { Window } from "nsh/desktop";
import { verified } from "./Isolation";

if (!verified) throw new Error("The isolation guard must run before the entry");

mount(() => (
  <Window id="main" title="Cursor BYOK AppKit Preflight" titleBar={{ style: "hidden", height: 44 }}>
    {() => <View class="flex-1 items-center justify-center">
      <Text testID="isolated-entry">AppKit preflight</Text>
    </View>}
  </Window>
));
