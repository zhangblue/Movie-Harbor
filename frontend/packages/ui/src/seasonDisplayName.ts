// 在后台与公开站展示季时优先采用自定义名称，并为旧数据生成默认标题。
export function seasonDisplayName(number: number, name?: string | null): string {
  return name?.trim() || `第 ${number} 季`;
}
