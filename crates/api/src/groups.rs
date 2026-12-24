/// Fixed business groups with Simplified Chinese display names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupId {
    Converters,
    EncodersDecoders,
    Formatters,
    Generators,
    Graphic,
    Testers,
    Text,
}

impl GroupId {
    pub const ALL: [GroupId; 7] = [
        GroupId::Converters,
        GroupId::EncodersDecoders,
        GroupId::Formatters,
        GroupId::Generators,
        GroupId::Graphic,
        GroupId::Testers,
        GroupId::Text,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            GroupId::Converters => "转换器",
            GroupId::EncodersDecoders => "编解码器",
            GroupId::Formatters => "格式化工具",
            GroupId::Generators => "生成器",
            GroupId::Graphic => "图像处理",
            GroupId::Testers => "测试工具",
            GroupId::Text => "文本处理",
        }
    }
}
