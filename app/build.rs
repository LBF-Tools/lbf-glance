fn main() {
    lbf_build::Resources {
        product: "LBF Glance",
        description: "LBF Glance — press Space in Explorer to preview files",
        icon: Some("res/app.ico"),
        manifest: true,
    }
    .compile();
}
