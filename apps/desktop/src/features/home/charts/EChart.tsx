import type { EChartsCoreOption, EChartsType } from "echarts/core";
import { useEffect, useRef, type MouseEventHandler } from "react";
import styles from "./EChart.module.scss";

type EChartsRuntime = typeof import("./echartsRuntime");

let echartsPromise: Promise<EChartsRuntime> | null = null;

function loadECharts(): Promise<EChartsRuntime> {
  if (!echartsPromise) {
    echartsPromise = import("./echartsRuntime");
  }
  return echartsPromise;
}

type EChartProps = {
  option: EChartsCoreOption;
  className?: string;
  onMouseEnter?: MouseEventHandler<HTMLDivElement>;
  onMouseLeave?: MouseEventHandler<HTMLDivElement>;
};

export function EChart({ option, className = styles.root, onMouseEnter, onMouseLeave }: EChartProps) {
  const element = useRef<HTMLDivElement>(null);
  const chartRef = useRef<EChartsType | null>(null);
  const optionRef = useRef(option);
  optionRef.current = option;

  useEffect(() => {
    const node = element.current;
    if (!node) return;
    let disposed = false;
    let observer: ResizeObserver | null = null;
    const frame = requestAnimationFrame(() => {
      void loadECharts().then(({ init }) => {
        if (disposed || !element.current) return;
        const chart = init(element.current, undefined, { renderer: "canvas" });
        chartRef.current = chart;
        chart.setOption(optionRef.current, { notMerge: true });
        observer = new ResizeObserver(() => chart.resize());
        observer.observe(element.current);
      });
    });
    return () => {
      disposed = true;
      cancelAnimationFrame(frame);
      observer?.disconnect();
      chartRef.current?.dispose();
      chartRef.current = null;
    };
  }, []);

  useEffect(() => {
    chartRef.current?.setOption(option, { notMerge: true });
  }, [option]);

  return <div ref={element} className={className} onMouseEnter={onMouseEnter} onMouseLeave={onMouseLeave} />;
}
