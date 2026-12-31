local Shop = { items = {}, count = 0, 10, 20, 30, ["two words"] = true }
Shop.__index = Shop

local function clamp(value, low, high)
    if value < low then
        return low
    elseif high < value then
        return high
    end
    return value
end

function Shop.new(name)
    local self = setmetatable({}, Shop)
    self.name = name or "unknown"
    self.isOpen = name ~= nil and #name > 0
    return self
end

function Shop:add(item, price, ...)
    local extra = select("#", ...)
    if not item or price <= 0 and extra == 0 then
        print("nothing to add", item)
        return false
    end
    self.items[item], self.count = clamp(price, 1, 100), self.count + 1
    return true, extra
end

function Shop:total()
    local sum, most = 0
    for name, price in pairs(self.items) do
        sum = sum + price
        if most == nil or self.items[most] < price then
            most = name
        end
    end
    for i = 1, 10, 2 do
        if i == 7 then
            break
        end
        sum = sum - i % 3
    end
    while sum > 1000 do
        sum = sum / 2
    end
    repeat
        local isDone = sum < 500
        sum = sum - 1
    until isDone
    return sum, most
end

local handlers = {
    close = function(shop)
        shop.isOpen = false
        return function()
            shop.isOpen = not shop.isOpen
        end
    end,
}
print(Shop.new("a \"quoted\"\nname").name .. " " .. handlers.close({}), clamp(5, 0, 3) ^ 2)
return Shop
