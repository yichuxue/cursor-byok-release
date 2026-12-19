import { Gateway } from "cursor-byok/native";
import { appInfo } from "nsh";
import { startDesktop } from "./src/shell/Application";

void startDesktop(new Gateway(appInfo()));
