select o.Id, c.Code, c.Name, c.Since, o.Number, o.Price, o.Made, o.Pickup, o.Paid, o.Note
from dbo.Orders o join dbo.Customers c on c.Id = o.CustomerId order by o.Id;
