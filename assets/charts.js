// Both addresses include a content hash and the installation's path.
const { drawBarChart } = await import(document.querySelector("script[data-charts]").dataset.charts);
for (const chart of document.querySelectorAll(".ink-bar-chart")) {
  drawBarChart(chart);
  chart.querySelector(".ink-bar-chart-data").removeAttribute("tabindex");
}
