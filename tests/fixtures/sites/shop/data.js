// Product catalogue of the fixture shop. Prices in VND.
var PRODUCTS = [
  { id: 1, name: "Áo thun cotton trắng", cat: "ao", price: 149000, sizes: ["S", "M", "L"] },
  { id: 2, name: "Áo sơ mi kẻ sọc", cat: "ao", price: 329000, sizes: ["M", "L", "XL"] },
  { id: 3, name: "Áo khoác gió", cat: "ao", price: 459000, sizes: ["M", "L"] },
  { id: 4, name: "Quần jean xanh", cat: "quan", price: 399000, sizes: ["29", "30", "31", "32"] },
  { id: 5, name: "Quần short kaki", cat: "quan", price: 219000, sizes: ["29", "30", "31"] },
  { id: 6, name: "Quần tây đen", cat: "quan", price: 359000, sizes: ["30", "31", "32"] },
  { id: 7, name: "Giày thể thao trắng", cat: "giay", price: 689000, sizes: ["39", "40", "41", "42"] },
  { id: 8, name: "Dép quai hậu", cat: "giay", price: 179000, sizes: ["39", "40", "41"] },
  { id: 9, name: "Giày lười da", cat: "giay", price: 829000, sizes: ["40", "41", "42"] },
  { id: 10, name: "Mũ lưỡi trai", cat: "phukien", price: 99000, sizes: [] },
  { id: 11, name: "Thắt lưng da", cat: "phukien", price: 259000, sizes: [] },
  { id: 12, name: "Ba lô chống nước", cat: "phukien", price: 549000, sizes: [] }
];
var CATEGORIES = { ao: "Áo", quan: "Quần", giay: "Giày dép", phukien: "Phụ kiện" };

function vnd(n) {
  return String(Math.round(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ".") + " ₫";
}
function cart() {
  try { return JSON.parse(localStorage.getItem("cart") || "[]"); } catch (e) { return []; }
}
function saveCart(items) {
  localStorage.setItem("cart", JSON.stringify(items));
}
function cartCount() {
  return cart().reduce(function (s, i) { return s + i.qty; }, 0);
}
function product(id) {
  return PRODUCTS.filter(function (p) { return p.id === id; })[0];
}
function header() {
  document.getElementById("cart-link").textContent = "Giỏ hàng (" + cartCount() + ")";
}
