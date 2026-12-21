import { startDesktop } from "./src/shell/Application";
import { createNativeGateway } from "./src/shell/NativeGateway";

void startDesktop(createNativeGateway());
