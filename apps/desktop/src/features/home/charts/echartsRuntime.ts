import { LineChart } from "echarts/charts";
import { GridComponent, TooltipComponent } from "echarts/components";
import { init, use } from "echarts/core";
import { CanvasRenderer } from "echarts/renderers";

use([LineChart, GridComponent, TooltipComponent, CanvasRenderer]);

export { init };
// zrender ships without a renderer, and the `use` above is what registers the canvas
// one. A chart drawn on zrender alone has to take `init` from here: importing it
// straight from zrender can run before this module has been evaluated.
export { init as initZRender } from "zrender";
